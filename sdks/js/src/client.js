// Jafari Storage client (JTP + the few S3 calls the SDK needs).
import { blake3 } from '@noble/hashes/blake3';
import { bytesToHex, utf8ToBytes } from '@noble/hashes/utils';
import { DEFAULT_PROFILE, chunks } from './cdc.js';
import { sign, uriEncode } from './sigv4.js';

export class JafariError extends Error {
  constructor(status, code, message, requestId, retryable) {
    super(`${status} ${code}: ${message}`);
    this.status = status;
    this.code = code;
    this.requestId = requestId;
    this.retryable = retryable;
  }
}

const hashHex = (bytes) => bytesToHex(blake3(bytes));

async function pool(items, limit, fn) {
  const results = new Array(items.length);
  let next = 0;
  const workers = Array.from({ length: Math.max(1, Math.min(limit, items.length)) }, async () => {
    while (next < items.length) {
      const i = next++;
      results[i] = await fn(items[i], i);
    }
  });
  await Promise.all(workers);
  return results;
}

export class JafariClient {
  /**
   * @param {object} options
   * @param {string} options.endpoint  e.g. "https://storage.example.com"
   * @param {string} options.accessKey
   * @param {string} options.secretKey
   * @param {string} [options.region]
   * @param {{min:number,avg:number,max:number}} [options.profile] chunking profile
   * @param {number} [options.concurrency]
   * @param {typeof fetch} [options.fetch]
   */
  constructor({ endpoint, accessKey, secretKey, region = 'us-east-1', profile = DEFAULT_PROFILE, concurrency = 4, fetch: fetchImpl }) {
    this.endpoint = endpoint.replace(/\/$/, '');
    this.host = new URL(this.endpoint).host;
    this.accessKey = accessKey;
    this.secretKey = secretKey;
    this.region = region;
    this.profile = profile;
    this.concurrency = concurrency;
    this.fetch = fetchImpl || globalThis.fetch.bind(globalThis);
  }

  static objectPath(prefix, bucket, key) {
    return `/jtp/v1/${prefix}/${bucket}/${uriEncode(key, true)}`;
  }

  /** Signed request; returns the Response (throws JafariError on errors). */
  async request(method, path, { query = [], body, json } = {}) {
    let bytes = body;
    const headers = {};
    if (json !== undefined) {
      bytes = utf8ToBytes(JSON.stringify(json));
      headers['content-type'] = 'application/json';
    }
    const signed = sign({
      method, host: this.host, path, query, body: bytes,
      accessKey: this.accessKey, secretKey: this.secretKey, region: this.region,
    });
    const url = this.endpoint + path + (signed.query ? `?${signed.query}` : '');
    const response = await this.fetch(url, { method, headers: { ...headers, ...signed.headers }, body: bytes });
    if (!response.ok && response.status !== 304) {
      const text = await response.text();
      let error = {};
      try {
        error = JSON.parse(text).error || {};
      } catch {
        const code = /<Code>([^<]+)<\/Code>/.exec(text);
        if (code) error.code = code[1];
      }
      throw new JafariError(response.status, error.code || 'Unknown', error.message || text, error.requestId, error.retryable ?? response.status >= 500);
    }
    return response;
  }

  async call(method, path, options) {
    const response = await this.request(method, path, options);
    const text = await response.text();
    return text ? JSON.parse(text) : null;
  }

  // ---- minimal S3 ------------------------------------------------------
  createBucket(bucket) {
    return this.request('PUT', `/${bucket}`);
  }

  async putObject(bucket, key, bytes, contentType) {
    const path = `/${bucket}/${uriEncode(key, true)}`;
    const signed = sign({ method: 'PUT', host: this.host, path, body: bytes, accessKey: this.accessKey, secretKey: this.secretKey, region: this.region });
    const headers = { ...signed.headers };
    if (contentType) headers['content-type'] = contentType;
    const r = await this.fetch(this.endpoint + path, { method: 'PUT', headers, body: bytes });
    if (!r.ok) throw new JafariError(r.status, 'PutObjectFailed', await r.text());
    return r.headers.get('etag');
  }

  async getObject(bucket, key) {
    const r = await this.request('GET', `/${bucket}/${uriEncode(key, true)}`);
    return new Uint8Array(await r.arrayBuffer());
  }

  // ---- discovery, media -----------------------------------------------
  capabilities() {
    return this.call('GET', '/jtp/v1/capabilities');
  }

  intents() {
    return this.call('GET', '/jtp/v1/intents');
  }

  manifest(bucket, key, versionId) {
    return this.call('GET', JafariClient.objectPath('manifests', bucket, key), { query: versionId ? [['versionId', versionId]] : [] });
  }

  /** A presigned adaptive-delivery URL, usable in <img src>. */
  deliveryUrl(bucket, key, { width, dpr, formats, variant, versionId, maxBytes, expires = 3600 } = {}) {
    const query = [];
    if (width) query.push(['w', String(width)]);
    if (dpr) query.push(['dpr', String(dpr)]);
    if (formats?.length) query.push(['formats', formats.join(',')]);
    if (variant) query.push(['variant', variant]);
    if (versionId) query.push(['versionId', versionId]);
    if (maxBytes) query.push(['maxBytes', String(maxBytes)]);
    const path = JafariClient.objectPath('delivery', bucket, key);
    const signed = sign({ method: 'GET', host: this.host, path, query, accessKey: this.accessKey, secretKey: this.secretKey, region: this.region, expires });
    return `${this.endpoint}${path}?${signed.query}`;
  }

  prefetchBudget() {
    return this.call('GET', '/jtp/v1/prefetch');
  }

  /** Full-text, semantic or hybrid search over the buckets the caller may list: one page of results. */
  async search(q, options = {}) {
    return (await this.searchPage(q, options)).results;
  }

  /** One page of a search; pass `next` back as `after` for the following page (`null` on the last). */
  searchPage(q, { bucket, prefix, mode, type, intent, limit, after } = {}) {
    const query = [['q', q]];
    if (bucket) query.push(['bucket', bucket]);
    if (prefix) query.push(['prefix', prefix]);
    if (mode) query.push(['mode', mode]);
    if (type) query.push(['type', type]);
    if (intent) query.push(['intent', intent]);
    if (limit) query.push(['limit', String(limit)]);
    if (after) query.push(['after', after]);
    return this.call('GET', '/jtp/v1/search', { query });
  }

  /** Every result of a search, page by page (at most the server's `maxResults`). */
  async *searchAll(q, options = {}) {
    let after = options.after;
    do {
      const page = await this.searchPage(q, { ...options, after });
      yield* page.results;
      after = page.next;
    } while (after);
  }

  /** The health passport of an object: status, verification, copies (JTP-SPEC §13). */
  objectHealth(bucket, key, versionId) {
    return this.call('GET', JafariClient.objectPath('health', bucket, key), { query: versionId ? [['versionId', versionId]] : [] });
  }

  // ---- delta transfer ---------------------------------------------------
  /** Upload `data`, sending only chunks the server does not hold. */
  async uploadDelta(bucket, key, data, options = {}) {
    const cuts = chunks(data, this.profile);
    const refs = cuts.map(([o, l]) => ({ hash: hashHex(data.subarray(o, o + l)), size: l }));
    for (let attempt = 1; ; attempt++) {
      const answer = await this.call('POST', '/jtp/v1/chunks/query', { json: { bucket, key, chunks: refs } });
      const seen = new Set();
      const todo = answer.missing.filter((i) => !seen.has(refs[i].hash) && seen.add(refs[i].hash));
      await pool(todo, this.concurrency, (i) => {
        const [o, l] = cuts[i];
        return this.request('PUT', `/jtp/v1/chunks/${refs[i].hash}`, {
          query: [['bucket', bucket], ['key', key]],
          body: data.subarray(o, o + l),
        });
      });
      try {
        const done = await this.call('POST', '/jtp/v1/delta/commit', { json: { ...options, bucket, key, chunks: refs } });
        return {
          ...done,
          uploadedChunks: todo.length,
          uploadedBytes: todo.reduce((s, i) => s + refs[i].size, 0),
        };
      } catch (err) {
        if (err.code === 'InvalidPart' && attempt < 3) continue;
        throw err;
      }
    }
  }

  /** Download an object, fetching only chunks missing from `local`. */
  async downloadDelta(bucket, key, local = new Uint8Array()) {
    const manifest = await this.call('GET', JafariClient.objectPath('delta', bucket, key));
    const have = new Map();
    for (const [o, l] of chunks(local, this.profile)) have.set(hashHex(local.subarray(o, o + l)), local.subarray(o, o + l));
    const fetchList = [...new Set(manifest.chunks.map((c) => c.hash).filter((h) => !have.has(h)))];
    let fetchedBytes = 0;
    await pool(fetchList, this.concurrency, async (hash) => {
      const r = await this.request('GET', `/jtp/v1/chunks/${hash}`, {
        query: [['bucket', bucket], ['key', key], ['versionId', manifest.versionId]],
      });
      const bytes = new Uint8Array(await r.arrayBuffer());
      if (hashHex(bytes) !== hash) throw new JafariError(0, 'ChunkCorrupted', `chunk ${hash} failed verification`);
      fetchedBytes += bytes.length;
      have.set(hash, bytes);
    });
    const out = new Uint8Array(manifest.size);
    let at = 0;
    for (const c of manifest.chunks) {
      out.set(have.get(c.hash), at);
      at += c.size;
    }
    return { data: out, versionId: manifest.versionId, fetchedBytes, reusedBytes: manifest.size - fetchedBytes };
  }

  // ---- resumable uploads ------------------------------------------------
  async resumable(bucket, key, options = {}) {
    const created = await this.call('POST', '/jtp/v1/uploads', { json: { ...options, bucket, key } });
    return new ResumableUpload(this, created.uploadId, created.partSize);
  }

  resume(uploadId, partSize) {
    return new ResumableUpload(this, uploadId, partSize);
  }

  // ---- object graph -----------------------------------------------------
  addRelation(bucket, key, relation, target) {
    return this.call('PUT', JafariClient.objectPath('relations', bucket, key), { json: { relation, target } });
  }

  deletePlan(bucket, key) {
    return this.call('GET', JafariClient.objectPath('delete-plan', bucket, key));
  }
}

export class ResumableUpload {
  constructor(client, id, partSize = 8 * 1024 * 1024) {
    this.client = client;
    this.id = id;
    this.partSize = partSize;
  }

  async received() {
    const status = await this.client.call('GET', `/jtp/v1/uploads/${this.id}`);
    return status.parts.map((p) => p.partNumber);
  }

  part(number, bytes) {
    return this.client.request('PUT', `/jtp/v1/uploads/${this.id}/parts/${number}`, { body: bytes });
  }

  /** Upload everything not yet received, then complete (resumable). */
  async upload(data) {
    const done = new Set(await this.received());
    const parts = [];
    for (let o = 0, n = 1; o < data.length; o += this.partSize, n++) {
      if (!done.has(n)) parts.push([n, data.subarray(o, o + this.partSize)]);
    }
    await pool(parts, this.client.concurrency, ([n, bytes]) => this.part(n, bytes));
    return this.complete();
  }

  complete() {
    return this.client.call('POST', `/jtp/v1/uploads/${this.id}/complete`, { json: {} });
  }

  abort() {
    return this.client.request('DELETE', `/jtp/v1/uploads/${this.id}`);
  }
}
