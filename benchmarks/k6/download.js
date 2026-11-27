// GET throughput over a fixed set of OBJECTS objects of SIZE_KB.
import { check } from 'k6';
import { createBucket, getObject, payload, putObject } from './lib/s3.js';

const sizeKb = Number(__ENV.SIZE_KB || 1024);
const objects = Number(__ENV.OBJECTS || 64);
export const options = {
  vus: Number(__ENV.VUS || 32),
  duration: __ENV.DURATION || '30s',
  thresholds: { http_req_failed: ['rate<0.01'] },
};

export function setup() {
  createBucket();
  const body = payload(sizeKb);
  for (let i = 0; i < objects; i++) putObject(`download/${i}`, body);
}

export default function () {
  const res = getObject(`download/${Math.floor(Math.random() * objects)}`);
  check(res, { 'GET 200': (r) => r.status === 200 });
}
