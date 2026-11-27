// End-to-end against a running node (sdks/e2e-server.sh); skipped otherwise.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { JafariClient, testData } from '../src/index.js';

const { JAFARI_ENDPOINT, JAFARI_ACCESS_KEY, JAFARI_SECRET_KEY } = process.env;
const SMALL = { min: 4096, avg: 16384, max: 65536 };

test('delta transfer, resumable uploads, delivery, prefetch', { skip: !JAFARI_ENDPOINT && 'JAFARI_ENDPOINT not set' }, async () => {
  const client = new JafariClient({ endpoint: JAFARI_ENDPOINT, accessKey: JAFARI_ACCESS_KEY, secretKey: JAFARI_SECRET_KEY, profile: SMALL });
  const caps = await client.capabilities();
  assert.equal(caps.features.deltaTransfer, true);
  const bucket = `js-${Date.now()}`;
  await client.createBucket(bucket);

  const v1 = testData(21, 1_500_000);
  const first = await client.uploadDelta(bucket, 'doc.bin', v1, { contentType: 'application/octet-stream' });
  assert.equal(first.uploadedChunks, first.chunks);
  const v2 = v1.slice();
  v2.fill(7, 600_000, 600_050);
  const second = await client.uploadDelta(bucket, 'doc.bin', v2);
  assert.ok(second.uploadedChunks <= 2, JSON.stringify(second));
  assert.deepEqual(await client.getObject(bucket, 'doc.bin'), v2);

  const down = await client.downloadDelta(bucket, 'doc.bin', v1);
  assert.deepEqual(down.data, v2);
  assert.ok(down.fetchedBytes < 200_000, String(down.fetchedBytes));

  const data = testData(22, 600_000);
  const up = await client.resumable(bucket, 'video/raw.mov', { contentType: 'video/quicktime' });
  const resumed = client.resume(up.id, 250_000);
  await resumed.part(1, data.subarray(0, 250_000));
  assert.deepEqual(await resumed.received(), [1]);
  const done = await resumed.upload(data);
  assert.equal(done.size, data.length);
  assert.deepEqual(await client.getObject(bucket, 'video/raw.mov'), data);

  await client.putObject(bucket, 'a b.txt', new TextEncoder().encode('hello'), 'text/plain');
  const url = client.deliveryUrl(bucket, 'a b.txt');
  const r = await fetch(url);
  assert.equal(r.status, 200, url);
  assert.equal(await r.text(), 'hello');
  assert.ok(r.headers.get('x-jafari-prefetch'));

  const budget = await client.prefetchBudget();
  assert.ok(budget.concurrency >= 1 && budget.bytesPerMinute > 0, JSON.stringify(budget));

  // The search index follows writes (asynchronously).
  let hits = [];
  for (let i = 0; i < 100 && hits.length === 0; i++) {
    hits = await client.search('hello', { bucket, mode: 'text' });
    if (hits.length === 0) await new Promise((r) => setTimeout(r, 100));
  }
  assert.equal(hits[0].key, 'a b.txt');
  assert.equal(hits[0].bucket, bucket);
});
