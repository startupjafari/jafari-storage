"""Deterministic generators for the CDC benchmark corpora (see make-corpora.sh).

    python3 -I gen.py text|log|random|sqlite OUT_PREFIX   -> OUT_PREFIX.v1, OUT_PREFIX.v2
    python3 -I gen.py jpeg-comment IN.jpg OUT.jpg         -> header segment inserted
"""

import os
import random
import shutil
import sqlite3
import struct
import sys

MIB = 1024 * 1024


def vocabulary(rng, n=8000):
    syllables = ["ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo", "ba", "de", "fu", "go",
                 "hi", "ja", "ze", "po", "an", "er", "is", "on", "ul", "ex", "or", "at"]
    words = set()
    while len(words) < n:
        words.add("".join(rng.choice(syllables) for _ in range(rng.randint(1, 4))))
    return sorted(words)


def prose(rng, words, size):
    """Markdown-like text with Zipf-distributed words."""
    weights = [1.0 / (i + 1) for i in range(len(words))]
    out, total = [], 0
    while total < size:
        if rng.random() < 0.05:
            line = "## " + " ".join(rng.choices(words, weights, k=rng.randint(2, 6))).title()
        else:
            sentences = []
            for _ in range(rng.randint(2, 8)):
                s = " ".join(rng.choices(words, weights, k=rng.randint(6, 20)))
                sentences.append(s[0].upper() + s[1:] + ".")
            line = " ".join(sentences)
        out.append(line + "\n\n")
        total += len(out[-1])
    return "".join(out).encode()[:size]


def edit(rng, data, edits, insert_source):
    """Insertions, deletions and overwrites at random offsets."""
    data = bytearray(data)
    for _ in range(edits):
        at = rng.randrange(len(data))
        kind = rng.random()
        n = rng.randint(1, 2048)
        if kind < 0.4:
            data[at:at] = insert_source(n)
        elif kind < 0.7:
            del data[at:at + n]
        else:
            data[at:at + n] = insert_source(min(n, len(data) - at))
    return bytes(data)


def write(prefix, v1, v2):
    with open(prefix + ".v1", "wb") as f:
        f.write(v1)
    with open(prefix + ".v2", "wb") as f:
        f.write(v2)


def text(prefix):
    rng = random.Random(1)
    words = vocabulary(rng)
    v1 = prose(rng, words, 16 * MIB)
    v2 = edit(rng, v1, 20, lambda n: prose(rng, words, n))
    write(prefix, v1, v2)


def log(prefix):
    rng = random.Random(2)
    services = ["api", "auth", "media", "search", "gc", "scrub", "outbox"]
    levels = ["INFO"] * 8 + ["WARN", "ERROR"]

    def lines(start, size):
        out, total, t = [], 0, start
        while total < size:
            t += rng.randint(1, 900)
            line = (f"2026-11-{1 + t // 86_400_000 % 28:02d}T{t // 3_600_000 % 24:02d}:"
                    f"{t // 60_000 % 60:02d}:{t // 1000 % 60:02d}.{t % 1000:03d}Z "
                    f"{rng.choice(levels)} {rng.choice(services)} request_id={rng.getrandbits(64):016x} "
                    f"status={rng.choice([200, 200, 200, 204, 206, 304, 403, 404, 500])} "
                    f"bytes={rng.randint(0, 10_000_000)} ms={rng.randint(0, 4000)}\n")
            out.append(line)
            total += len(line)
        return "".join(out).encode()[:size], t

    v1, t = lines(0, 32 * MIB)
    tail, _ = lines(t, 2 * MIB)
    write(prefix, v1, v1 + tail)


def random_edits(prefix):
    rng = random.Random(3)
    v1 = rng.randbytes(64 * MIB)
    v2 = edit(rng, v1, 10, rng.randbytes)
    write(prefix, v1, v2)


def sqlite(prefix):
    """~64 MiB database; the second version updates, inserts and deletes a
    few hundred rows (pages change in place, the file grows at the end)."""
    rng = random.Random(4)
    words = vocabulary(rng, 4000)
    path = prefix + ".v1"
    for p in (prefix + ".v1", prefix + ".v2"):
        if os.path.exists(p):
            os.remove(p)
    db = sqlite3.connect(path)
    db.execute("PRAGMA page_size = 4096")
    db.execute("PRAGMA journal_mode = DELETE")
    db.execute("CREATE TABLE docs (id INTEGER PRIMARY KEY, owner TEXT, title TEXT, body TEXT, "
               "updated INTEGER)")
    db.execute("CREATE INDEX docs_owner ON docs (owner, updated)")

    def body():
        return " ".join(rng.choices(words, k=rng.randint(60, 300)))

    rows = 0
    while os.path.getsize(path) < 64 * MIB:
        db.executemany("INSERT INTO docs (owner, title, body, updated) VALUES (?, ?, ?, ?)",
                       [(f"user{rng.randint(1, 5000)}", " ".join(rng.choices(words, k=5)),
                         body(), rng.randint(0, 10**9)) for _ in range(2000)])
        db.commit()
        rows += 2000
    db.close()
    shutil.copyfile(prefix + ".v1", prefix + ".v2")
    db = sqlite3.connect(prefix + ".v2")
    for _ in range(100):
        db.execute("UPDATE docs SET body = ?, updated = ? WHERE id = ?",
                   (body(), rng.randint(0, 10**9), rng.randint(1, rows)))
    db.executemany("INSERT INTO docs (owner, title, body, updated) VALUES (?, ?, ?, ?)",
                   [(f"user{rng.randint(1, 5000)}", "new", body(), rng.randint(0, 10**9))
                    for _ in range(100)])
    for _ in range(50):
        db.execute("DELETE FROM docs WHERE id = ?", (rng.randint(1, rows),))
    db.commit()
    db.close()


def jpeg_comment(src, dst):
    """Insert a ~2 KiB COM segment after the JFIF header, as a metadata
    editor does (the entropy-coded image data stays byte-identical)."""
    with open(src, "rb") as f:
        data = f.read()
    assert data[:2] == b"\xff\xd8", "not a JPEG"
    at = 2
    if data[2:4] == b"\xff\xe0":  # skip APP0 (JFIF)
        at = 4 + struct.unpack(">H", data[4:6])[0]
    comment = ("Copyright 2026 Example Photographer; camera=Model X; lens=35mm; "
               "keywords=campus,lecture,students; " * 24).encode()[:2000]
    segment = b"\xff\xfe" + struct.pack(">H", len(comment) + 2) + comment
    with open(dst, "wb") as f:
        f.write(data[:at] + segment + data[at:])


def main():
    cmd = sys.argv[1]
    if cmd == "jpeg-comment":
        jpeg_comment(sys.argv[2], sys.argv[3])
        return
    {"text": text, "log": log, "random": random_edits, "sqlite": sqlite}[cmd](sys.argv[2])


if __name__ == "__main__":
    main()
