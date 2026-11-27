import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { blake3 } from '@noble/hashes/blake3';
import { bytesToHex } from '@noble/hashes/utils';
import { chunks, testData } from '../src/cdc.js';
import { gearHex } from '../src/cdc.js';

const vectors = JSON.parse(readFileSync(new URL('../../cdc-vectors.json', import.meta.url)));

test('gear table matches', () => {
  assert.equal(gearHex(0), vectors.gear[0]);
  assert.equal(gearHex(255), vectors.gear[255]);
});

for (const c of vectors.cases) {
  test(`JTP FastCDC v1 vectors: ${c.name}`, () => {
    const data = testData(c.seed, c.length);
    const got = chunks(data, c.profile);
    assert.deepEqual(got.map(([, l]) => l), c.lengths);
    assert.deepEqual(got.map(([o, l]) => bytesToHex(blake3(data.subarray(o, o + l)))), c.blake3);
  });
}
