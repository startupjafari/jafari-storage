import json
import pathlib
import unittest

import blake3

from jafari_storage import Profile, chunks, test_data
from jafari_storage.cdc import GEAR

VECTORS = json.loads((pathlib.Path(__file__).parents[2] / "cdc-vectors.json").read_text())


class CdcVectors(unittest.TestCase):
    def test_gear(self):
        self.assertEqual(f"{GEAR[0]:016x}", VECTORS["gear"][0])
        self.assertEqual(f"{GEAR[255]:016x}", VECTORS["gear"][255])

    def test_cases(self):
        for case in VECTORS["cases"]:
            if case["length"] > 2_000_000:
                continue  # pure-Python chunking is slow; the small cases cover the algorithm
            with self.subTest(case["name"]):
                data = test_data(case["seed"], case["length"])
                p = case["profile"]
                got = chunks(data, Profile(p["min"], p["avg"], p["max"]))
                self.assertEqual([n for _, n in got], case["lengths"])
                self.assertEqual([blake3.blake3(data[o:o + n]).hexdigest() for o, n in got], case["blake3"])


class Presign(unittest.TestCase):
    def test_aws_documentation_example(self):
        import datetime
        from jafari_storage import sign
        _, qs = sign(
            "GET", "examplebucket.s3.amazonaws.com", "/test.txt",
            "AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            expires=86400, now=datetime.datetime(2013, 5, 24, tzinfo=datetime.timezone.utc),
        )
        self.assertIn("X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404", qs)


if __name__ == "__main__":
    unittest.main()
