"""Request building and response handling, against a fake transport."""

import io
import json
import unittest
import urllib.error
from unittest import mock
from urllib.parse import parse_qsl, urlparse

from jafari_storage import Client, JafariError


class FakeResponse:
    def __init__(self, body):
        self.status, self.headers, self._body = 200, {}, json.dumps(body).encode()

    def read(self):
        return self._body

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


def transport(*answers):
    """Patch urlopen with canned answers; returns the list of requests seen."""
    seen, queue = [], list(answers)

    def urlopen(req, timeout=None):
        seen.append(req)
        status, body = queue.pop(0)
        if status >= 300:
            raise urllib.error.HTTPError(req.full_url, status, "error", {}, io.BytesIO(json.dumps(body).encode()))
        return FakeResponse(body)

    return seen, mock.patch("urllib.request.urlopen", urlopen)


class ClientRequests(unittest.TestCase):
    def setUp(self):
        self.client = Client("http://127.0.0.1:9400", "AK", "SK")

    def test_search_page_sends_filters_and_cursor(self):
        seen, patch = transport((200, {"query": "big budget", "mode": "text", "results": [{"key": "a"}], "next": "20.abc"}))
        with patch:
            page = self.client.search_page("big budget", bucket="b", mode="keyword", intent="document", limit=20, after="0.abc")
        self.assertEqual(page["next"], "20.abc")
        url = urlparse(seen[0].full_url)
        self.assertEqual(url.path, "/jtp/v1/search")
        self.assertEqual(dict(parse_qsl(url.query)), {
            "q": "big budget", "bucket": "b", "mode": "keyword", "intent": "document", "limit": "20", "after": "0.abc",
        })
        self.assertTrue(seen[0].get_header("Authorization").startswith("AWS4-HMAC-SHA256 Credential=AK/"))

    def test_search_all_follows_cursors(self):
        seen, patch = transport(
            (200, {"results": [{"key": "a"}, {"key": "b"}], "next": "2.f"}),
            (200, {"results": [{"key": "c"}], "next": None}),
        )
        with patch:
            keys = [hit["key"] for hit in self.client.search_all("q", limit=2)]
        self.assertEqual(keys, ["a", "b", "c"])
        self.assertNotIn("after", dict(parse_qsl(urlparse(seen[0].full_url).query)))
        self.assertEqual(dict(parse_qsl(urlparse(seen[1].full_url).query))["after"], "2.f")

    def test_object_health_addresses_the_object(self):
        seen, patch = transport(
            (200, {"status": "healthy", "readable": True}),
            (404, {"error": {"code": "NoSuchKey", "message": "no such key", "requestId": "R1", "retryable": False}}),
        )
        with patch:
            self.assertEqual(self.client.object_health("b", "dir/a b.txt", version_id="v1")["status"], "healthy")
            with self.assertRaises(JafariError) as err:
                self.client.object_health("b", "gone")
        url = urlparse(seen[0].full_url)
        self.assertEqual(url.path, "/jtp/v1/health/b/dir/a%20b.txt")
        self.assertEqual(dict(parse_qsl(url.query)), {"versionId": "v1"})
        self.assertEqual((err.exception.status, err.exception.code, err.exception.request_id), (404, "NoSuchKey", "R1"))


if __name__ == "__main__":
    unittest.main()
