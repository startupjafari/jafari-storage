// AWS Signature Version 4 for Jafari Storage (service `s3`), header and
// presigned-query forms.
import { hmac } from '@noble/hashes/hmac';
import { sha256 } from '@noble/hashes/sha2';
import { bytesToHex, utf8ToBytes } from '@noble/hashes/utils';

const EMPTY_SHA256 = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855';

/** RFC 3986 encoding as SigV4 wants it. */
export function uriEncode(value, keepSlash = false) {
  const encoded = encodeURIComponent(value).replace(
    /[!'()*]/g,
    (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase(),
  );
  return keepSlash ? encoded.replace(/%2F/g, '/') : encoded;
}

function amzDate(date) {
  return date.toISOString().replace(/[-:]/g, '').replace(/\.\d{3}/, '');
}

function signingKey(secret, date, region) {
  const k1 = hmac(sha256, utf8ToBytes('AWS4' + secret), utf8ToBytes(date));
  const k2 = hmac(sha256, k1, utf8ToBytes(region));
  const k3 = hmac(sha256, k2, utf8ToBytes('s3'));
  return hmac(sha256, k3, utf8ToBytes('aws4_request'));
}

function canonicalQuery(params) {
  return [...params]
    .map(([k, v]) => [uriEncode(k), uriEncode(v)])
    .sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : a[1] < b[1] ? -1 : 1))
    .map(([k, v]) => `${k}=${v}`)
    .join('&');
}

/**
 * Sign a request. `path` must already be URI-encoded; `query` is a list of
 * [name, value] pairs. Returns headers (header form) or the signed query
 * string (presigned form, when `expires` is given).
 */
export function sign({ method, host, path, query = [], body, accessKey, secretKey, region = 'us-east-1', expires, now = new Date() }) {
  const stamp = amzDate(now);
  const date = stamp.slice(0, 8);
  const scope = `${date}/${region}/s3/aws4_request`;
  const presigned = expires !== undefined;
  let payloadHash;
  let headers;
  let params = [...query];
  if (presigned) {
    payloadHash = 'UNSIGNED-PAYLOAD';
    headers = { host };
    params.push(
      ['X-Amz-Algorithm', 'AWS4-HMAC-SHA256'],
      ['X-Amz-Credential', `${accessKey}/${scope}`],
      ['X-Amz-Date', stamp],
      ['X-Amz-Expires', String(expires)],
      ['X-Amz-SignedHeaders', 'host'],
    );
  } else {
    payloadHash = body && body.length ? bytesToHex(sha256(body)) : EMPTY_SHA256;
    headers = { host, 'x-amz-content-sha256': payloadHash, 'x-amz-date': stamp };
  }
  const names = Object.keys(headers).sort();
  const canonical = [
    method,
    path,
    canonicalQuery(params),
    names.map((n) => `${n}:${String(headers[n]).trim()}\n`).join(''),
    names.join(';'),
    payloadHash,
  ].join('\n');
  const toSign = ['AWS4-HMAC-SHA256', stamp, scope, bytesToHex(sha256(utf8ToBytes(canonical)))].join('\n');
  const signature = bytesToHex(hmac(sha256, signingKey(secretKey, date, region), utf8ToBytes(toSign)));
  if (presigned) {
    params.push(['X-Amz-Signature', signature]);
    return { query: canonicalQuery(params) };
  }
  const out = { ...headers };
  delete out.host;
  out.authorization = `AWS4-HMAC-SHA256 Credential=${accessKey}/${scope}, SignedHeaders=${names.join(';')}, Signature=${signature}`;
  return { headers: out, query: canonicalQuery(params) };
}
