import { test } from 'node:test';
import assert from 'node:assert/strict';
import { PrefetchScheduler } from '../src/prefetch.js';

function fakeClient(budget) {
  return {
    prefetchBudget: async () => budget,
    deliveryUrl: (bucket, key) => `https://x/${bucket}/${key}`,
  };
}

test('respects concurrency and the byte budget', async () => {
  let active = 0;
  let peak = 0;
  const loaded = [];
  const client = fakeClient({ bytesPerMinute: 1000, concurrency: 2, ttlSeconds: 30 });
  const s = new PrefetchScheduler(client, {
    load: async (url) => {
      active++;
      peak = Math.max(peak, active);
      await new Promise((r) => setTimeout(r, 10));
      active--;
      loaded.push(url);
      return 300;
    },
  });
  await Promise.all(['a', 'b', 'c', 'd', 'e'].map((k, i) => s.enqueue('m', k, { priority: i, estimatedBytes: 300 })));
  await s.drain();
  assert.equal(peak, 2);
  assert.equal(loaded.length, 3, 'the fourth would exceed 1000 bytes per minute');
  assert.equal(loaded[0], 'https://x/m/e', 'highest priority first');
});

test('a zero budget (node under pressure) prefetches nothing', async () => {
  const s = new PrefetchScheduler(fakeClient({ bytesPerMinute: 0, concurrency: 0, ttlSeconds: 30 }), {
    load: async () => assert.fail('must not load'),
  });
  await s.enqueue('m', 'a');
});
