# Jafari Storage SDK for Kotlin (JVM)

Install: `implementation("io.github.startupjafari:jafari-storage:X.Y.Z")` from
Maven Central (once published; see
[Releasing](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md#releasing)).

JVM 21, `java.net.http`; dependencies Bouncy Castle (BLAKE3) and `org.json`.
Calls are blocking — run them on `Dispatchers.IO` from coroutines.

```kotlin
import dev.jafari.storage.*

val client = JafariClient("https://storage.example.com", accessKey, secretKey)
val r = client.uploadDelta("docs", "report.pdf", bytes, WriteOptions(contentType = "application/pdf"))
println("sent ${r.uploadedChunks}/${r.chunks} chunks")
val fresh = client.downloadDelta("docs", "report.pdf", oldBytes).data

val url = client.deliveryUrl("media", "cover.jpg", width = 640, dpr = 2.0)

val upload = client.resumable("media", "clip.mov", WriteOptions(contentType = "video/quicktime"))
upload.upload(video)   // later: client.resume(upload.id, upload.partSize).upload(video)

val hits = client.search("quarterly budget", bucket = "docs", mode = "hybrid")
val page = client.searchPage("budget", limit = 50)       // page.next -> after = ...
val all = client.searchAll("budget", mode = "keyword")
val passport = client.objectHealth("docs", "report.pdf") // status, lastVerified, copies
```

Tests: `gradle test` (end-to-end with `JAFARI_ENDPOINT`, see
[sdks/README.md](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md)).
