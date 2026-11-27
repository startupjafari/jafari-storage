import { test } from 'node:test';
import assert from 'node:assert/strict';
import { sign } from '../src/sigv4.js';

// The GET example from the Amazon S3 SigV4 documentation (header form) —
// with a Range header that we do not sign, so compare the presigned example.
test('presigned URL matches the AWS documentation example', () => {
  const out = sign({
    method: 'GET',
    host: 'examplebucket.s3.amazonaws.com',
    path: '/test.txt',
    accessKey: 'AKIAIOSFODNN7EXAMPLE',
    secretKey: 'wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY',
    expires: 86400,
    now: new Date('2013-05-24T00:00:00Z'),
  });
  assert.match(out.query, /(^|&)X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404(&|$)/);
});
