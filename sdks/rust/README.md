# jafari-sdk (Rust)

Install: `cargo add jafari-sdk` (once published; see
[Releasing](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md#releasing)).

```rust
use jafari_sdk::{Client, Config, DeliveryOptions, SearchOptions, WriteOptions};

let client = Client::new(Config::new("https://storage.example.com", access_key, secret_key))?;
let report = client
    .upload_delta("docs", "report.pdf", &bytes, &WriteOptions {
        content_type: Some("application/pdf".into()),
        ..Default::default()
    })
    .await?;
println!("sent {} of {} chunks", report.uploaded_chunks, report.chunks);

let fresh = client.download_delta("docs", "report.pdf", &old_bytes).await?;
let url = client.delivery_url("media", "cover.jpg", &DeliveryOptions {
    width: Some(640), dpr: Some(2.0), ..Default::default()
})?;
let upload = client.resumable("media", "clip.mov", &WriteOptions::default()).await?;
upload.upload(&video).await?;          // resume later with client.resume(id, part_size)
let hits = client
    .search("quarterly budget", &SearchOptions { mode: Some("hybrid".into()), ..Default::default() })
    .await?;
let page = client.search_page("budget", &SearchOptions { limit: Some(50), ..Default::default() }).await?;
let passport = client.object_health("docs", "report.pdf", None).await?; // status, lastVerified, copies
```

`cdc` exposes the chunker (`cdc::chunks(data, Profile::DEFAULT)`). Tests:
`cargo test -p jafari-sdk` (end-to-end with `JAFARI_ENDPOINT`, see
[sdks/README.md](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md)).
