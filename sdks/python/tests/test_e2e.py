import os
import time
import unittest
import urllib.request

from jafari_storage import Client, JafariError, Profile, test_data

ENDPOINT = os.environ.get("JAFARI_ENDPOINT")
SMALL = Profile(4096, 16384, 65536)


@unittest.skipUnless(ENDPOINT, "JAFARI_ENDPOINT not set")
class EndToEnd(unittest.TestCase):
    def test_everything(self):
        c = Client(ENDPOINT, os.environ["JAFARI_ACCESS_KEY"], os.environ["JAFARI_SECRET_KEY"], profile=SMALL)
        self.assertTrue(c.capabilities()["features"]["deltaTransfer"])
        bucket = f"py-{int(time.time() * 1000)}"
        c.create_bucket(bucket)

        v1 = test_data(31, 600_000)
        first = c.upload_delta(bucket, "doc.bin", v1)
        self.assertEqual(first["uploadedChunks"], first["chunks"])
        v2 = bytearray(v1)
        v2[300_000:300_040] = b"\x07" * 40
        v2 = bytes(v2)
        second = c.upload_delta(bucket, "doc.bin", v2, content_type="application/octet-stream")
        self.assertLessEqual(second["uploadedChunks"], 2)
        self.assertEqual(c.get_object(bucket, "doc.bin"), v2)
        down = c.download_delta(bucket, "doc.bin", v1)
        self.assertEqual(down["data"], v2)
        self.assertLess(down["fetchedBytes"], 200_000)

        data = test_data(32, 500_000)
        up = c.resumable(bucket, "clip.mov", content_type="video/quicktime")
        up = c.resume(up.id, 200_000)
        up.part(1, data[:200_000])
        self.assertEqual(up.received(), [1])
        self.assertEqual(up.upload(data)["size"], len(data))
        self.assertEqual(c.get_object(bucket, "clip.mov"), data)

        c.put_object(bucket, "a b.txt", b"hello", "text/plain")
        with urllib.request.urlopen(c.delivery_url(bucket, "a b.txt")) as r:
            self.assertEqual(r.read(), b"hello")
            self.assertTrue(r.headers["x-jafari-prefetch"])
        self.assertGreaterEqual(c.prefetch_budget()["concurrency"], 1)

        hits = []
        for _ in range(100):
            hits = c.search("hello", bucket=bucket, mode="text")
            if hits:
                break
            time.sleep(0.1)
        self.assertEqual(hits[0]["key"], "a b.txt")

        for name in ("p1.txt", "p2.txt", "p3.txt"):
            c.put_object(bucket, f"pages/{name}", b"paged words", "text/plain")
        keys = []
        for _ in range(100):
            keys = sorted(h["key"] for h in c.search_all("paged", bucket=bucket, mode="keyword", limit=2))
            if len(keys) == 3:
                break
            time.sleep(0.1)
        self.assertEqual(keys, ["pages/p1.txt", "pages/p2.txt", "pages/p3.txt"])
        first = c.search_page("paged", bucket=bucket, mode="text", limit=2)
        self.assertEqual(len(first["results"]), 2)
        last = c.search_page("paged", bucket=bucket, mode="text", limit=2, after=first["next"])
        self.assertEqual((len(last["results"]), last["next"]), (1, None))

        self.assertTrue(c.capabilities()["features"]["objectHealth"])
        passport = c.object_health(bucket, "a b.txt")
        self.assertEqual(passport["status"], "healthy")
        self.assertTrue(passport["readable"])
        self.assertEqual(passport["segments"]["total"], 1)
        self.assertGreaterEqual(passport["copies"]["minimum"], 1)
        with self.assertRaises(JafariError) as missing:
            c.object_health(bucket, "missing.txt")
        self.assertEqual(missing.exception.status, 404)


if __name__ == "__main__":
    unittest.main()
