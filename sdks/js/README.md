# @startupjafari/storage (JavaScript)

Install: `npm install @startupjafari/storage` (once published; see
[Releasing](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md#releasing)).

Works in browsers and Node 18+ (global `fetch`); ES modules, TypeScript
declarations included. Dependency: `@noble/hashes` (BLAKE3, SHA-256, HMAC).

```js
import { JafariClient, PrefetchScheduler } from '@startupjafari/storage';

const jafari = new JafariClient({ endpoint, accessKey, secretKey });

const r = await jafari.uploadDelta('docs', 'report.pdf', bytes, { contentType: 'application/pdf' });
console.log(`sent ${r.uploadedChunks}/${r.chunks} chunks`);
const { data } = await jafari.downloadDelta('docs', 'report.pdf', oldBytes);

const src = jafari.deliveryUrl('media', 'cover.jpg', { width: 640, dpr: 2, formats: ['avif', 'webp'] });

const upload = await jafari.resumable('media', 'clip.mov', { contentType: 'video/quicktime' });
await upload.upload(video);   // later: jafari.resume(upload.id, upload.partSize).upload(video)

const hits = await jafari.search('quarterly budget', { mode: 'hybrid', bucket: 'docs' });
const page = await jafari.searchPage('budget', { limit: 50 });   // page.next → { after: page.next }
for await (const hit of jafari.searchAll('budget', { mode: 'keyword' })) console.log(hit.key);
const passport = await jafari.objectHealth('docs', 'report.pdf');  // status, lastVerified, copies
```

**Prefetching.** `PrefetchScheduler` warms caches with likely-next media
(highest `priority` first) while staying inside the server's budget, which
shrinks with the node's load and stops prefetching at zero:

```js
const prefetch = new PrefetchScheduler(jafari);
prefetch.enqueue('media', 'next.jpg', { priority: 2, width: 640, dpr: 2 });
prefetch.cancel('media', 'next.jpg');
prefetch.stop();
```

Never let prefetching compete with user requests: keep priorities for
likely-next items only.

Tests: `npm test` (end-to-end with `JAFARI_ENDPOINT`, see
[sdks/README.md](https://github.com/startupjafari/jafari-storage/blob/main/sdks/README.md)).
