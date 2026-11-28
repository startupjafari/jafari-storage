"""Jafari Storage client: JTP plus the few S3 calls the SDK needs."""

import json
import urllib.error
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from typing import Any, Dict, Iterator, List, Optional, Tuple
from urllib.parse import urlparse

import blake3

from .cdc import DEFAULT_PROFILE, Profile, chunks
from .sigv4 import sign, uri_encode


class JafariError(Exception):
    def __init__(self, status: int, code: str, message: str, request_id=None, retryable=False):
        super().__init__(f"{status} {code}: {message}")
        self.status, self.code, self.request_id, self.retryable = status, code, request_id, retryable


def _hash(data) -> str:
    return blake3.blake3(data).hexdigest()


class Client:
    def __init__(
        self,
        endpoint: str,
        access_key: str,
        secret_key: str,
        region: str = "us-east-1",
        profile: Profile = DEFAULT_PROFILE,
        concurrency: int = 4,
        timeout: float = 60.0,
    ):
        self.endpoint = endpoint.rstrip("/")
        self.host = urlparse(self.endpoint).netloc
        self.access_key, self.secret_key, self.region = access_key, secret_key, region
        self.profile, self.concurrency, self.timeout = profile, concurrency, timeout

    # ---- plumbing ---------------------------------------------------------
    def request(
        self,
        method: str,
        path: str,
        query: Optional[List[Tuple[str, str]]] = None,
        body: bytes = b"",
        json_body: Any = None,
        content_type: Optional[str] = None,
    ) -> Tuple[int, Dict[str, str], bytes]:
        if json_body is not None:
            body = json.dumps(json_body).encode()
            content_type = "application/json"
        headers, qs = sign(method, self.host, path, self.access_key, self.secret_key, query, body, self.region)
        if content_type:
            headers["content-type"] = content_type
        url = self.endpoint + path + (f"?{qs}" if qs else "")
        req = urllib.request.Request(url, data=body if body else None, method=method, headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as response:
                return response.status, dict(response.headers), response.read()
        except urllib.error.HTTPError as err:
            text = err.read().decode(errors="replace")
            try:
                e = json.loads(text).get("error", {})
            except ValueError:
                e = {"code": "Unknown", "message": text}
            raise JafariError(err.code, e.get("code", "Unknown"), e.get("message", text), e.get("requestId"), e.get("retryable", err.code >= 500)) from None

    def call(self, method: str, path: str, **kwargs) -> Any:
        _, _, body = self.request(method, path, **kwargs)
        return json.loads(body) if body else None

    @staticmethod
    def object_path(prefix: str, bucket: str, key: str) -> str:
        return f"/jtp/v1/{prefix}/{bucket}/{uri_encode(key, keep_slash=True)}"

    # ---- minimal S3 -----------------------------------------------------
    def create_bucket(self, bucket: str) -> None:
        self.request("PUT", f"/{bucket}")

    def put_object(self, bucket: str, key: str, data: bytes, content_type: Optional[str] = None) -> str:
        _, headers, _ = self.request("PUT", f"/{bucket}/{uri_encode(key, True)}", body=data, content_type=content_type)
        return headers.get("ETag", "")

    def get_object(self, bucket: str, key: str) -> bytes:
        return self.request("GET", f"/{bucket}/{uri_encode(key, True)}")[2]

    # ---- discovery, media -----------------------------------------------
    def capabilities(self) -> Dict[str, Any]:
        return self.call("GET", "/jtp/v1/capabilities")

    def intents(self) -> Dict[str, Any]:
        return self.call("GET", "/jtp/v1/intents")

    def manifest(self, bucket: str, key: str, version_id: Optional[str] = None) -> Dict[str, Any]:
        query = [("versionId", version_id)] if version_id else []
        return self.call("GET", self.object_path("manifests", bucket, key), query=query)

    def delivery_url(
        self,
        bucket: str,
        key: str,
        width: Optional[int] = None,
        dpr: Optional[float] = None,
        formats: Optional[List[str]] = None,
        variant: Optional[str] = None,
        version_id: Optional[str] = None,
        max_bytes: Optional[int] = None,
        expires: int = 3600,
    ) -> str:
        """A presigned adaptive-delivery URL (usable without credentials)."""
        query = []
        if width:
            query.append(("w", str(width)))
        if dpr:
            query.append(("dpr", str(dpr)))
        if formats:
            query.append(("formats", ",".join(formats)))
        if variant:
            query.append(("variant", variant))
        if version_id:
            query.append(("versionId", version_id))
        if max_bytes:
            query.append(("maxBytes", str(max_bytes)))
        path = self.object_path("delivery", bucket, key)
        _, qs = sign("GET", self.host, path, self.access_key, self.secret_key, query, b"", self.region, expires=expires)
        return f"{self.endpoint}{path}?{qs}"

    def prefetch_budget(self) -> Dict[str, Any]:
        return self.call("GET", "/jtp/v1/prefetch")

    def search(self, q: str, **options) -> List[Dict[str, Any]]:
        """Full-text, semantic or hybrid search over the buckets the caller
        may list: the results of one page (options as for `search_page`)."""
        return self.search_page(q, **options)["results"]

    def search_page(
        self,
        q: str,
        bucket: Optional[str] = None,
        prefix: Optional[str] = None,
        mode: Optional[str] = None,
        content_type: Optional[str] = None,
        intent: Optional[str] = None,
        limit: Optional[int] = None,
        after: Optional[str] = None,
    ) -> Dict[str, Any]:
        """One page of a search: ``{"query", "mode", "results", "next"}``.

        ``mode`` is ``text`` (alias ``keyword``), ``semantic`` or ``hybrid``;
        pass ``next`` back as ``after`` for the following page (``None`` on
        the last one).
        """
        query = [("q", q)]
        for name, value in (("bucket", bucket), ("prefix", prefix), ("mode", mode),
                            ("type", content_type), ("intent", intent), ("limit", limit),
                            ("after", after)):
            if value:
                query.append((name, str(value)))
        return self.call("GET", "/jtp/v1/search", query=query)

    def search_all(self, q: str, **options) -> Iterator[Dict[str, Any]]:
        """Every result of a search, page by page (up to the server's ``maxResults``)."""
        while True:
            page = self.search_page(q, **options)
            yield from page["results"]
            if not page.get("next"):
                return
            options["after"] = page["next"]

    def object_health(self, bucket: str, key: str, version_id: Optional[str] = None) -> Dict[str, Any]:
        """The health passport of an object: status, verification, copies (JTP-SPEC §13)."""
        query = [("versionId", version_id)] if version_id else []
        return self.call("GET", self.object_path("health", bucket, key), query=query)

    # ---- delta transfer ---------------------------------------------------
    def upload_delta(self, bucket: str, key: str, data: bytes, **options) -> Dict[str, Any]:
        """Upload `data`, sending only chunks the server does not hold.

        Options: content_type, intent, cache_control, metadata, tags.
        """
        view = memoryview(data)
        cuts = chunks(data, self.profile)
        refs = [{"hash": _hash(view[o:o + n]), "size": n} for o, n in cuts]
        meta = {
            "contentType": options.get("content_type"),
            "intent": options.get("intent"),
            "cacheControl": options.get("cache_control"),
            "metadata": options.get("metadata") or {},
            "tags": options.get("tags") or {},
        }
        meta = {k: v for k, v in meta.items() if v not in (None, {})}
        for attempt in range(1, 4):
            missing = self.call("POST", "/jtp/v1/chunks/query", json_body={"bucket": bucket, "key": key, "chunks": refs})["missing"]
            seen, todo = set(), []
            for i in missing:
                if refs[i]["hash"] not in seen:
                    seen.add(refs[i]["hash"])
                    todo.append(i)

            def put(i):
                o, n = cuts[i]
                self.request("PUT", f"/jtp/v1/chunks/{refs[i]['hash']}", query=[("bucket", bucket), ("key", key)], body=bytes(view[o:o + n]))

            with ThreadPoolExecutor(max_workers=max(1, self.concurrency)) as pool:
                list(pool.map(put, todo))
            try:
                done = self.call("POST", "/jtp/v1/delta/commit", json_body={**meta, "bucket": bucket, "key": key, "chunks": refs})
            except JafariError as err:
                if err.code == "InvalidPart" and attempt < 3:
                    continue
                raise
            done.update(uploadedChunks=len(todo), uploadedBytes=sum(refs[i]["size"] for i in todo))
            return done
        raise JafariError(409, "InvalidPart", "chunks kept expiring")

    def download_delta(self, bucket: str, key: str, local: bytes = b"") -> Dict[str, Any]:
        """Download an object, fetching only chunks missing from `local`."""
        manifest = self.call("GET", self.object_path("delta", bucket, key))
        view = memoryview(local)
        have = {_hash(view[o:o + n]): bytes(view[o:o + n]) for o, n in chunks(local, self.profile)}
        wanted = list(dict.fromkeys(c["hash"] for c in manifest["chunks"] if c["hash"] not in have))

        def fetch(h):
            body = self.request(
                "GET", f"/jtp/v1/chunks/{h}",
                query=[("bucket", bucket), ("key", key), ("versionId", manifest["versionId"])],
            )[2]
            if _hash(body) != h:
                raise JafariError(0, "ChunkCorrupted", f"chunk {h} failed verification")
            return h, body

        with ThreadPoolExecutor(max_workers=max(1, self.concurrency)) as pool:
            fetched = dict(pool.map(fetch, wanted))
        fetched_bytes = sum(len(b) for b in fetched.values())
        have.update(fetched)
        data = b"".join(have[c["hash"]] for c in manifest["chunks"])
        if len(data) != manifest["size"]:
            raise JafariError(0, "SizeMismatch", "assembled object has the wrong size")
        return {
            "data": data,
            "versionId": manifest["versionId"],
            "fetchedBytes": fetched_bytes,
            "reusedBytes": len(data) - fetched_bytes,
        }

    # ---- resumable uploads ------------------------------------------------
    def resumable(self, bucket: str, key: str, content_type: Optional[str] = None, intent: Optional[str] = None) -> "ResumableUpload":
        body = {"bucket": bucket, "key": key}
        if content_type:
            body["contentType"] = content_type
        if intent:
            body["intent"] = intent
        created = self.call("POST", "/jtp/v1/uploads", json_body=body)
        return ResumableUpload(self, created["uploadId"], created["partSize"])

    def resume(self, upload_id: str, part_size: int) -> "ResumableUpload":
        return ResumableUpload(self, upload_id, part_size)

    # ---- object graph -----------------------------------------------------
    def add_relation(self, bucket: str, key: str, relation: str, target_bucket: str, target_key: str):
        return self.call(
            "PUT", self.object_path("relations", bucket, key),
            json_body={"relation": relation, "target": {"bucket": target_bucket, "key": target_key}},
        )

    def delete_plan(self, bucket: str, key: str):
        return self.call("GET", self.object_path("delete-plan", bucket, key))


class ResumableUpload:
    def __init__(self, client: Client, upload_id: str, part_size: int):
        self.client, self.id, self.part_size = client, upload_id, part_size

    def received(self) -> List[int]:
        return [p["partNumber"] for p in self.client.call("GET", f"/jtp/v1/uploads/{self.id}")["parts"]]

    def part(self, number: int, data: bytes) -> None:
        self.client.request("PUT", f"/jtp/v1/uploads/{self.id}/parts/{number}", body=data)

    def upload(self, data: bytes) -> Dict[str, Any]:
        """Upload everything not yet received, then complete (resumable)."""
        done = set(self.received())
        for n, offset in enumerate(range(0, len(data), self.part_size), start=1):
            if n not in done:
                self.part(n, data[offset:offset + self.part_size])
        return self.complete()

    def complete(self) -> Dict[str, Any]:
        return self.client.call("POST", f"/jtp/v1/uploads/{self.id}/complete", json_body={})

    def abort(self) -> None:
        self.client.request("DELETE", f"/jtp/v1/uploads/{self.id}")
