# JafariStorage (Swift)

Install with Swift Package Manager:
`.package(url: "https://github.com/startupjafari/jafari-storage", from: "X.Y.Z")`
and the product `JafariStorage` (the repository root `Package.swift` points
here; versions are the repository release tags).

Swift 5.9+, async/await, `URLSession` (FoundationNetworking on Linux);
dependency `swift-crypto`. BLAKE3 is a pure-Swift port checked against the
official test vectors.

```swift
import JafariStorage

let client = JafariClient(endpoint: "https://storage.example.com", accessKey: accessKey, secretKey: secretKey)
let r = try await client.uploadDelta("docs", "report.pdf", bytes, options: WriteOptions(contentType: "application/pdf"))
print("sent \(r.uploadedChunks)/\(r.chunks) chunks")
let fresh = try await client.downloadDelta("docs", "report.pdf", local: oldBytes).data

let url = client.deliveryURL("media", "cover.jpg", width: 640, dpr: 2, formats: ["avif", "webp"])

let upload = try await client.resumable("media", "clip.mov", options: WriteOptions(contentType: "video/quicktime"))
_ = try await upload.upload(video)   // later: client.resume(upload.id, partSize: upload.partSize)

let hits = try await client.search("quarterly budget", bucket: "docs", mode: "hybrid")
let page = try await client.searchPage("budget", limit: 50)        // page.next -> after:
let all = try await client.searchAll("budget", mode: "keyword")
let passport = try await client.objectHealth("docs", "report.pdf") // status, lastVerified, copies
```

Tests: `swift test` (end-to-end with `JAFARI_ENDPOINT`, see
[sdks/README.md](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md)).
