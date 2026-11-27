"""JTP FastCDC v1 — identical boundaries to every other Jafari SDK.

See sdks/rust/src/cdc.rs for the normative description.
"""

from typing import List, Tuple

M64 = (1 << 64) - 1
GEAR_SEED = 0x4A61666172694344


class Profile:
    __slots__ = ("min", "avg", "max")

    def __init__(self, min: int, avg: int, max: int):  # noqa: A002 - mirrors the spec
        if avg & (avg - 1) or not (min < avg < max):
            raise ValueError("avg must be a power of two and min < avg < max")
        self.min, self.avg, self.max = min, avg, max


DEFAULT_PROFILE = Profile(262144, 1048576, 4194304)


def splitmix64(state: List[int]) -> int:
    state[0] = (state[0] + 0x9E3779B97F4A7C15) & M64
    z = state[0]
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & M64
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & M64
    return z ^ (z >> 31)


def _gear() -> List[int]:
    state = [GEAR_SEED]
    return [splitmix64(state) for _ in range(256)]


GEAR = _gear()


def cut(data, start: int, end: int, profile: Profile = DEFAULT_PROFILE) -> int:
    """Length of the chunk starting at data[start]."""
    n = end - start
    if n <= profile.min:
        return n
    bits = profile.avg.bit_length() - 1
    mask_s = (M64 << (64 - (bits + 1))) & M64
    mask_l = (M64 << (64 - (bits - 1))) & M64
    stop = min(n, profile.max)
    normal = min(n, profile.avg)
    gear = GEAR
    h = 0
    i = profile.min
    while i < normal:
        h = ((h << 1) + gear[data[start + i]]) & M64
        if not h & mask_s:
            return i + 1
        i += 1
    while i < stop:
        h = ((h << 1) + gear[data[start + i]]) & M64
        if not h & mask_l:
            return i + 1
        i += 1
    return stop


def chunks(data, profile: Profile = DEFAULT_PROFILE) -> List[Tuple[int, int]]:
    """Chunk boundaries as (offset, length)."""
    out, offset = [], 0
    while offset < len(data):
        length = cut(data, offset, len(data), profile)
        out.append((offset, length))
        offset += length
    return out


def test_data(seed: int, length: int) -> bytes:
    """Deterministic test data (little-endian SplitMix64 words)."""
    state = [seed]
    out = bytearray()
    while len(out) < length:
        out += splitmix64(state).to_bytes(8, "little")
    return bytes(out[:length])
