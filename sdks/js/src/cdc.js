// JTP FastCDC v1 — identical boundaries to every other Jafari SDK.
// See sdks/rust/src/cdc.rs for the normative description.

export const DEFAULT_PROFILE = Object.freeze({ min: 262144, avg: 1048576, max: 4194304 });
export const GEAR_SEED = 0x4a61666172694344n;
const M64 = (1n << 64n) - 1n;

/** SplitMix64; `state` is a one-element BigInt array. */
export function splitmix64(state) {
  state[0] = (state[0] + 0x9e3779b97f4a7c15n) & M64;
  let z = state[0];
  z = ((z ^ (z >> 30n)) * 0xbf58476d1ce4e5b9n) & M64;
  z = ((z ^ (z >> 27n)) * 0x94d049bb133111ebn) & M64;
  return z ^ (z >> 31n);
}

// The gear table as 32-bit halves (the rolling hash runs on two uint32s).
const GEAR_HI = new Uint32Array(256);
const GEAR_LO = new Uint32Array(256);
{
  const state = [GEAR_SEED];
  for (let i = 0; i < 256; i++) {
    const g = splitmix64(state);
    GEAR_HI[i] = Number(g >> 32n);
    GEAR_LO[i] = Number(g & 0xffffffffn);
  }
}

export function gearHex(i) {
  return GEAR_HI[i].toString(16).padStart(8, '0') + GEAR_LO[i].toString(16).padStart(8, '0');
}

function topMask(bits) {
  if (bits < 1 || bits > 32) throw new RangeError('avg must be between 2^2 and 2^31');
  return (0xffffffff << (32 - bits)) >>> 0;
}

/** Length of the chunk starting at `data[start]`. */
export function cut(data, start, end, profile = DEFAULT_PROFILE) {
  const n = end - start;
  if (n <= profile.min) return n;
  const bits = Math.log2(profile.avg);
  const maskS = topMask(bits + 1);
  const maskL = topMask(bits - 1);
  const stop = Math.min(n, profile.max);
  const normal = Math.min(n, profile.avg);
  let hi = 0;
  let lo = 0;
  let i = profile.min;
  for (; i < stop; i++) {
    // h = (h << 1) + GEAR[b]  (mod 2^64)
    const b = data[start + i];
    const carryOut = lo >>> 31;
    hi = ((hi << 1) | carryOut) >>> 0;
    lo = (lo << 1) >>> 0;
    const sum = lo + GEAR_LO[b];
    lo = sum >>> 0;
    hi = (hi + GEAR_HI[b] + (sum > 0xffffffff ? 1 : 0)) >>> 0;
    if ((hi & (i < normal ? maskS : maskL)) === 0) return i + 1;
  }
  return stop;
}

/** Chunk boundaries as [offset, length] pairs. */
export function chunks(data, profile = DEFAULT_PROFILE) {
  const out = [];
  let offset = 0;
  while (offset < data.length) {
    const len = cut(data, offset, data.length, profile);
    out.push([offset, len]);
    offset += len;
  }
  return out;
}

/** Deterministic test data (little-endian SplitMix64 words). */
export function testData(seed, length) {
  const out = new Uint8Array(length);
  const state = [BigInt(seed)];
  for (let i = 0; i < length; i += 8) {
    let v = splitmix64(state);
    for (let j = 0; j < 8 && i + j < length; j++) {
      out[i + j] = Number(v & 0xffn);
      v >>= 8n;
    }
  }
  return out;
}
