"""AWS Signature Version 4 (service s3): header and presigned forms."""

import datetime
import hashlib
import hmac
from typing import Dict, List, Optional, Tuple
from urllib.parse import quote

EMPTY_SHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"


def uri_encode(value: str, keep_slash: bool = False) -> str:
    return quote(value, safe="/-_.~" if keep_slash else "-_.~")


def _query(params: List[Tuple[str, str]]) -> str:
    pairs = sorted((uri_encode(k), uri_encode(v)) for k, v in params)
    return "&".join(f"{k}={v}" for k, v in pairs)


def _key(secret: str, date: str, region: str) -> bytes:
    k = hmac.new(("AWS4" + secret).encode(), date.encode(), hashlib.sha256).digest()
    k = hmac.new(k, region.encode(), hashlib.sha256).digest()
    k = hmac.new(k, b"s3", hashlib.sha256).digest()
    return hmac.new(k, b"aws4_request", hashlib.sha256).digest()


def sign(
    method: str,
    host: str,
    path: str,
    access_key: str,
    secret_key: str,
    query: Optional[List[Tuple[str, str]]] = None,
    body: bytes = b"",
    region: str = "us-east-1",
    expires: Optional[int] = None,
    now: Optional[datetime.datetime] = None,
) -> Tuple[Dict[str, str], str]:
    """Return (headers, canonical query). `path` must be URI-encoded."""
    now = now or datetime.datetime.now(datetime.timezone.utc)
    stamp = now.strftime("%Y%m%dT%H%M%SZ")
    date = stamp[:8]
    scope = f"{date}/{region}/s3/aws4_request"
    params = list(query or [])
    if expires is not None:
        payload = "UNSIGNED-PAYLOAD"
        headers = {"host": host}
        params += [
            ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
            ("X-Amz-Credential", f"{access_key}/{scope}"),
            ("X-Amz-Date", stamp),
            ("X-Amz-Expires", str(expires)),
            ("X-Amz-SignedHeaders", "host"),
        ]
    else:
        payload = hashlib.sha256(body).hexdigest() if body else EMPTY_SHA256
        headers = {"host": host, "x-amz-content-sha256": payload, "x-amz-date": stamp}
    names = sorted(headers)
    canonical = "\n".join(
        [
            method,
            path,
            _query(params),
            "".join(f"{n}:{headers[n].strip()}\n" for n in names),
            ";".join(names),
            payload,
        ]
    )
    to_sign = "\n".join(
        ["AWS4-HMAC-SHA256", stamp, scope, hashlib.sha256(canonical.encode()).hexdigest()]
    )
    signature = hmac.new(_key(secret_key, date, region), to_sign.encode(), hashlib.sha256).hexdigest()
    if expires is not None:
        params.append(("X-Amz-Signature", signature))
        return {}, _query(params)
    out = {k: v for k, v in headers.items() if k != "host"}
    out["authorization"] = (
        f"AWS4-HMAC-SHA256 Credential={access_key}/{scope}, "
        f"SignedHeaders={';'.join(names)}, Signature={signature}"
    )
    return out, _query(params)
