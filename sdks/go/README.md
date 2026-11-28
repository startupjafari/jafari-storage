# Jafari Storage SDK for Go

Install: `go get github.com/startupjafari/jafari-storage/sdks/go@latest`
(versions are the repository tags `sdks/go/vX.Y.Z`).

Standard library HTTP; dependency `lukechampine.com/blake3`.

```go
import jafari "github.com/startupjafari/jafari-storage/sdks/go"

c, err := jafari.New("https://storage.example.com", accessKey, secretKey)
r, err := c.UploadDelta(ctx, "docs", "report.pdf", data, jafari.WriteOptions{ContentType: "application/pdf"})
fmt.Printf("sent %d/%d chunks\n", r.UploadedChunks, r.Chunks)
d, err := c.DownloadDelta(ctx, "docs", "report.pdf", oldData)

url := c.DeliveryURL("media", "cover.jpg", jafari.DeliveryOptions{Width: 640, DPR: 2})

up, err := c.Resumable(ctx, "media", "clip.mov", jafari.WriteOptions{ContentType: "video/quicktime"})
_, err = up.Upload(ctx, video) // later: c.Resume(id, partSize).Upload(ctx, video)

hits, err := c.Search(ctx, "quarterly budget", jafari.SearchOptions{Mode: "hybrid", Bucket: "docs"})
page, err := c.SearchPage(ctx, "budget", jafari.SearchOptions{Limit: 50}) // page.Next -> After
all, err := c.SearchAll(ctx, "budget", jafari.SearchOptions{Mode: "keyword"})
passport, err := c.ObjectHealth(ctx, "docs", "report.pdf", "") // status, lastVerified, copies
```

Tests: `go test ./...` (end-to-end with `JAFARI_ENDPOINT`, see
[sdks/README.md](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md)).
