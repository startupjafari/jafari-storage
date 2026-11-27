// PUT throughput: each iteration uploads one object of SIZE_KB.
import { check } from 'k6';
import { createBucket, payload, putObject } from './lib/s3.js';

const sizeKb = Number(__ENV.SIZE_KB || 1024);
export const options = {
  vus: Number(__ENV.VUS || 16),
  duration: __ENV.DURATION || '30s',
  thresholds: { http_req_failed: ['rate<0.01'] },
};

export function setup() {
  createBucket();
}

const body = payload(sizeKb);

export default function () {
  const res = putObject(`upload/${__VU}/${__ITER}`, body);
  check(res, { 'PUT 200': (r) => r.status === 200 });
}
