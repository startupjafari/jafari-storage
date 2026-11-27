package jafari

// JTP FastCDC v1 — identical boundaries to every other Jafari SDK.
// See sdks/rust/src/cdc.rs for the normative description.

import "math/bits"

// Profile bounds chunk sizes; Avg must be a power of two.
type Profile struct{ Min, Avg, Max int }

// DefaultProfile: 256 KiB / 1 MiB / 4 MiB.
var DefaultProfile = Profile{Min: 256 << 10, Avg: 1 << 20, Max: 4 << 20}

// GearSeed seeds the SplitMix64 gear table ("JafariCD").
const GearSeed uint64 = 0x4A61666172694344

// SplitMix64 advances state and returns the next value.
func SplitMix64(state *uint64) uint64 {
	*state += 0x9E3779B97F4A7C15
	z := *state
	z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9
	z = (z ^ (z >> 27)) * 0x94D049BB133111EB
	return z ^ (z >> 31)
}

var gear = func() (t [256]uint64) {
	s := GearSeed
	for i := range t {
		t[i] = SplitMix64(&s)
	}
	return
}()

// Cut returns the length of the chunk starting at data[0].
func Cut(data []byte, p Profile) int {
	n := len(data)
	if n <= p.Min {
		return n
	}
	b := uint(bits.TrailingZeros(uint(p.Avg)))
	maskS := ^uint64(0) << (64 - (b + 1))
	maskL := ^uint64(0) << (64 - (b - 1))
	end, normal := min(n, p.Max), min(n, p.Avg)
	var h uint64
	i := p.Min
	for ; i < normal; i++ {
		h = (h << 1) + gear[data[i]]
		if h&maskS == 0 {
			return i + 1
		}
	}
	for ; i < end; i++ {
		h = (h << 1) + gear[data[i]]
		if h&maskL == 0 {
			return i + 1
		}
	}
	return end
}

// Chunk is a slice of the input.
type Chunk struct{ Offset, Length int }

// Chunks splits data into content-defined chunks.
func Chunks(data []byte, p Profile) []Chunk {
	var out []Chunk
	for o := 0; o < len(data); {
		l := Cut(data[o:], p)
		out = append(out, Chunk{o, l})
		o += l
	}
	return out
}

// TestData returns deterministic bytes (little-endian SplitMix64 words).
func TestData(seed uint64, length int) []byte {
	out := make([]byte, 0, length+8)
	s := seed
	for len(out) < length {
		v := SplitMix64(&s)
		for j := 0; j < 8; j++ {
			out = append(out, byte(v>>(8*j)))
		}
	}
	return out[:length]
}
