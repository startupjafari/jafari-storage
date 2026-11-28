# jafari-storage (Python)

Install: `pip install jafari-storage` (once published; see
[Releasing](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md#releasing)).

Python 3.9+, synchronous, standard-library HTTP; dependency `blake3`.

```python
from jafari_storage import Client

client = Client("https://storage.example.com", access_key, secret_key)
r = client.upload_delta("docs", "report.pdf", data, content_type="application/pdf")
print(f"sent {r['uploadedChunks']}/{r['chunks']} chunks")
fresh = client.download_delta("docs", "report.pdf", local=old_data)["data"]

url = client.delivery_url("media", "cover.jpg", width=640, dpr=2, formats=["avif", "webp"])

upload = client.resumable("media", "clip.mov", content_type="video/quicktime")
upload.upload(video)          # later: client.resume(upload.id, upload.part_size).upload(video)

hits = client.search("quarterly budget", mode="hybrid", bucket="docs")
page = client.search_page("budget", limit=50)        # page["next"] -> after=...
keys = [h["key"] for h in client.search_all("budget", mode="keyword")]
passport = client.object_health("docs", "report.pdf")  # status, lastVerified, copies
```

Tests: `python -m unittest discover -s tests` (end-to-end with `JAFARI_ENDPOINT`, see
[sdks/README.md](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md)).
