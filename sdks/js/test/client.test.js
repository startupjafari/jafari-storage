// Request building and response handling, against a fake fetch.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { JafariClient, JafariError } from '../src/index.js';

function fakeClient(answers) {
  const seen = [];
  const fetch = async (url, init) => {
    seen.push({ url: new URL(url), init });
    const [status, body] = answers.shift();
    return new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
  };
  const client = new JafariClient({ endpoint: 'http://127.0.0.1:9400', accessKey: 'AK', secretKey: 'SK', fetch });
  return { client, seen };
}

test('searchPage sends filters and the cursor, and returns next', async () => {
  const { client, seen } = fakeClient([[200, { query: 'big budget', mode: 'text', results: [{ key: 'a' }], next: '20.abc' }]]);
  const page = await client.searchPage('big budget', { bucket: 'b', mode: 'keyword', intent: 'document', limit: 20, after: '0.abc' });
  assert.equal(page.next, '20.abc');
  assert.deepEqual(page.results, [{ key: 'a' }]);
  const { url, init } = seen[0];
  assert.equal(url.pathname, '/jtp/v1/search');
  assert.deepEqual(Object.fromEntries(url.searchParams), {
    q: 'big budget', bucket: 'b', mode: 'keyword', intent: 'document', limit: '20', after: '0.abc',
  });
  assert.match(init.headers.authorization, /^AWS4-HMAC-SHA256 Credential=AK\//);
});

test('searchAll follows cursors until the last page', async () => {
  const { client, seen } = fakeClient([
    [200, { results: [{ key: 'a' }, { key: 'b' }], next: '2.f' }],
    [200, { results: [{ key: 'c' }], next: null }],
  ]);
  const keys = [];
  for await (const hit of client.searchAll('q', { limit: 2 })) keys.push(hit.key);
  assert.deepEqual(keys, ['a', 'b', 'c']);
  assert.equal(seen[0].url.searchParams.get('after'), null);
  assert.equal(seen[1].url.searchParams.get('after'), '2.f');
  assert.equal(await client.search('q').catch(() => 'drained'), 'drained', 'no answers left');
});

test('objectHealth addresses the object and surfaces errors', async () => {
  const { client, seen } = fakeClient([
    [200, { status: 'healthy', readable: true, copies: { minimum: 2 } }],
    [404, { error: { code: 'NoSuchKey', message: 'no such key', requestId: 'R1', retryable: false } }],
  ]);
  const passport = await client.objectHealth('b', 'dir/a b.txt', 'v1');
  assert.equal(passport.status, 'healthy');
  assert.equal(seen[0].url.pathname, '/jtp/v1/health/b/dir/a%20b.txt');
  assert.equal(seen[0].url.searchParams.get('versionId'), 'v1');
  await assert.rejects(client.objectHealth('b', 'gone'), (err) => {
    assert.ok(err instanceof JafariError);
    assert.equal(err.status, 404);
    assert.equal(err.code, 'NoSuchKey');
    assert.equal(err.requestId, 'R1');
    return true;
  });
});
