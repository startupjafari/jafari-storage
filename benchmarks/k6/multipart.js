// Multipart uploads: PARTS parts of PART_MB each, then completion.
import { check } from 'k6';
import { createBucket, multipartUpload, payload } from './lib/s3.js';

const partMb = Number(__ENV.PART_MB || 5);
const parts = Number(__ENV.PARTS || 4);
export const options = {
  vus: Number(__ENV.VUS || 4),
  duration: __ENV.DURATION || '30s',
  thresholds: { http_req_failed: ['rate<0.01'] },
};

export function setup() {
  createBucket();
}

const part = payload(partMb * 1024);

export default function () {
  const res = multipartUpload(`multipart/${__VU}/${__ITER}`, part, parts);
  check(res, { 'complete 200': (r) => r.status === 200 && !String(r.body).includes('<Error>') });
}
