// A StudentHub-like mix: 70% reads, 20% small writes, 5% listings,
// 5% deletes, over a working set of small objects (avatars, documents).
import { check } from 'k6';
import http from 'k6/http';
import { createBucket, deleteObject, getObject, listObjects, payload, putObject } from './lib/s3.js';

const objects = Number(__ENV.OBJECTS || 500);
const sizeKb = Number(__ENV.SIZE_KB || 64);
export const options = {
  vus: Number(__ENV.VUS || 32),
  duration: __ENV.DURATION || '30s',
  thresholds: { http_req_failed: ['rate<0.01'] },
};

// Reads of keys deleted a moment earlier answer 404; not a failure here.
http.setResponseCallback(http.expectedStatuses(200, 204, 404));

export function setup() {
  createBucket();
  const body = payload(sizeKb);
  for (let i = 0; i < objects; i++) putObject(`mixed/${i % 20}/${i}`, body);
}

const body = payload(sizeKb);

export default function () {
  const i = Math.floor(Math.random() * objects);
  const key = `mixed/${i % 20}/${i}`;
  const roll = Math.random();
  if (roll < 0.7) {
    // A key may be briefly gone after a delete below; that is fine.
    check(getObject(key), { 'GET ok': (r) => r.status === 200 || r.status === 404 });
  } else if (roll < 0.9) {
    check(putObject(key, body), { 'PUT 200': (r) => r.status === 200 });
  } else if (roll < 0.95) {
    check(listObjects(`mixed/${i % 20}/`), { 'LIST 200': (r) => r.status === 200 });
  } else {
    check(deleteObject(key), { 'DELETE 204': (r) => r.status === 204 });
  }
}
