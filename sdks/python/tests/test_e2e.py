import os
import time
import unittest
import urllib.request

from jafari_storage import Client, Profile, test_data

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


if __name__ == "__main__":
    unittest.main()
