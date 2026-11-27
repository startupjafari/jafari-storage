// Minimal S3 client for k6: path-style requests signed with SigV4
// (UNSIGNED-PAYLOAD, so large bodies are not hashed in JavaScript).
import http from 'k6/http';
import crypto from 'k6/crypto';

export const config = {
  endpoint: (__ENV.S3_ENDPOINT || 'http://127.0.0.1:9000').replace(/\/$/, ''),
  region: __ENV.S3_REGION || 'us-east-1',
  accessKey: __ENV.S3_ACCESS_KEY || 'JSBENCHKEY0000000001',
  secretKey: __ENV.S3_SECRET_KEY || 'bench-secret-key-0123456789abcdefghij',
  bucket: __ENV.BUCKET || 'k6-bench',
};

const host = config.endpoint.replace(/^https?:\/\//, '');

function encode(segment) {
  return encodeURIComponent(segment).replace(/[!'()*]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
}

function canonicalQuery(query) {
  return Object.keys(query)
    .sort()
    .map((k) => `${encode(k)}=${encode(String(query[k]))}`)
    .join('&');
}

function amzDate(now) {
  return now.toISOString().replace(/[-:]/g, '').replace(/\.\d{3}/, '');
}

function signingKey(date) {
  const kDate = crypto.hmac('sha256', 'AWS4' + config.secretKey, date, 'binary');
  const kRegion = crypto.hmac('sha256', kDate, config.region, 'binary');
  const kService = crypto.hmac('sha256', kRegion, 's3', 'binary');
  return crypto.hmac('sha256', kService, 'aws4_request', 'binary');
}

let cachedKey = { date: '', key: null };

/** Send a signed request. `key` may be empty (bucket-level requests). */
export function request(method, key, { query = {}, body = null, headers = {}, tags = {} } = {}) {
  const path = '/' + encode(config.bucket) + (key ? '/' + key.split('/').map(encode).join('/') : '');
  const now = new Date();
  const stamp = amzDate(now);
  const date = stamp.slice(0, 8);
  if (cachedKey.date !== date) cachedKey = { date, key: signingKey(date) };
  const all = Object.assign({}, headers, {
    host,
    'x-amz-content-sha256': 'UNSIGNED-PAYLOAD',
    'x-amz-date': stamp,
  });
  const names = Object.keys(all).map((n) => n.toLowerCase()).sort();
  const lower = {};
  for (const [n, v] of Object.entries(all)) lower[n.toLowerCase()] = String(v).trim();
  const canonical = [
    method,
    path,
    canonicalQuery(query),
    names.map((n) => `${n}:${lower[n]}\n`).join(''),
    names.join(';'),
    'UNSIGNED-PAYLOAD',
  ].join('\n');
  const scope = `${date}/${config.region}/s3/aws4_request`;
  const toSign = ['AWS4-HMAC-SHA256', stamp, scope, crypto.sha256(canonical, 'hex')].join('\n');
  const signature = crypto.hmac('sha256', cachedKey.key, toSign, 'hex');
  const outHeaders = Object.assign({}, all, {
    Authorization: `AWS4-HMAC-SHA256 Credential=${config.accessKey}/${scope}, SignedHeaders=${names.join(';')}, Signature=${signature}`,
  });
  delete outHeaders.host;
  const qs = canonicalQuery(query);
  const url = config.endpoint + path + (qs ? '?' + qs : '');
  return http.request(method, url, body, { headers: outHeaders, tags, responseType: method === 'GET' ? 'none' : 'text' });
}

export const putObject = (key, body) => request('PUT', key, { body, tags: { op: 'PutObject' } });
export const getObject = (key) => request('GET', key, { tags: { op: 'GetObject' } });
export const deleteObject = (key) => request('DELETE', key, { tags: { op: 'DeleteObject' } });
export const listObjects = (prefix) =>
  request('GET', '', { query: { 'list-type': 2, prefix, 'max-keys': 100 }, tags: { op: 'ListObjectsV2' } });
export const createBucket = () => request('PUT', '', { tags: { op: 'CreateBucket' } });

export function multipartUpload(key, part, parts) {
  const created = request('POST', key, { query: { uploads: '' }, tags: { op: 'CreateMultipartUpload' } });
  const id = /<UploadId>([^<]+)<\/UploadId>/.exec(created.body || '');
  if (!id) return created;
  const etags = [];
  for (let n = 1; n <= parts; n++) {
    const res = request('PUT', key, {
      query: { partNumber: n, uploadId: id[1] },
      body: part,
      tags: { op: 'UploadPart' },
    });
    etags.push(res.headers.Etag || res.headers.ETag || '');
  }
  const xml =
    '<CompleteMultipartUpload>' +
    etags.map((e, i) => `<Part><PartNumber>${i + 1}</PartNumber><ETag>${e}</ETag></Part>`).join('') +
    '</CompleteMultipartUpload>';
  return request('POST', key, { query: { uploadId: id[1] }, body: xml, tags: { op: 'CompleteMultipartUpload' } });
}

/** A body of `kib` KiB (built once per VU). */
export function payload(kib) {
  return 'x'.repeat(kib * 1024);
}
