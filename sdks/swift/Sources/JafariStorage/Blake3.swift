// BLAKE3 (hash mode, 32-byte output), a direct port of the reference
// implementation. Used to address chunks; not optimised for throughput.
import Foundation


private let IV: [UInt32] = [
    0x6A09_E667, 0xBB67_AE85, 0x3C6E_F372, 0xA54F_F53A,
    0x510E_527F, 0x9B05_688C, 0x1F83_D9AB, 0x5BE0_CD19,
]
private let PERMUTATION = [2, 6, 3, 10, 7, 0, 4, 13, 1, 11, 12, 5, 9, 14, 15, 8]
private let CHUNK_START: UInt32 = 1, CHUNK_END: UInt32 = 2, PARENT: UInt32 = 4, ROOT: UInt32 = 8
private let BLOCK_LEN = 64, CHUNK_LEN = 1024

@inline(__always) private func rotr(_ x: UInt32, _ n: UInt32) -> UInt32 { (x >> n) | (x << (32 - n)) }

@inline(__always) private func g(_ s: inout [UInt32], _ a: Int, _ b: Int, _ c: Int, _ d: Int, _ mx: UInt32, _ my: UInt32) {
    s[a] = s[a] &+ s[b] &+ mx; s[d] = rotr(s[d] ^ s[a], 16)
    s[c] = s[c] &+ s[d]; s[b] = rotr(s[b] ^ s[c], 12)
    s[a] = s[a] &+ s[b] &+ my; s[d] = rotr(s[d] ^ s[a], 8)
    s[c] = s[c] &+ s[d]; s[b] = rotr(s[b] ^ s[c], 7)
}

private func compress(_ cv: [UInt32], _ block: [UInt32], _ counter: UInt64, _ len: UInt32, _ flags: UInt32) -> [UInt32] {
    var s = cv + Array(IV[0..<4]) + [UInt32(truncatingIfNeeded: counter), UInt32(truncatingIfNeeded: counter >> 32), len, flags]
    var m = block
    for round in 0..<7 {
        g(&s, 0, 4, 8, 12, m[0], m[1]); g(&s, 1, 5, 9, 13, m[2], m[3])
        g(&s, 2, 6, 10, 14, m[4], m[5]); g(&s, 3, 7, 11, 15, m[6], m[7])
        g(&s, 0, 5, 10, 15, m[8], m[9]); g(&s, 1, 6, 11, 12, m[10], m[11])
        g(&s, 2, 7, 8, 13, m[12], m[13]); g(&s, 3, 4, 9, 14, m[14], m[15])
        if round < 6 { m = PERMUTATION.map { m[$0] } }
    }
    for i in 0..<8 { s[i] ^= s[i + 8]; s[i + 8] ^= cv[i] }
    return s
}

private func words(_ bytes: ArraySlice<UInt8>) -> [UInt32] {
    var block = [UInt8](repeating: 0, count: BLOCK_LEN)
    for (i, b) in bytes.enumerated() { block[i] = b }
    var out = [UInt32](repeating: 0, count: 16)
    for i in 0..<16 {
        let b0 = UInt32(block[4 * i])
        let b1: UInt32 = UInt32(block[4 * i + 1]) << 8
        let b2: UInt32 = UInt32(block[4 * i + 2]) << 16
        let b3: UInt32 = UInt32(block[4 * i + 3]) << 24
        out[i] = b0 | b1 | b2 | b3
    }
    return out
}

private struct Output {
    let cv: [UInt32], block: [UInt32], counter: UInt64, len: UInt32, flags: UInt32
    func chainingValue() -> [UInt32] { Array(compress(cv, block, counter, len, flags)[0..<8]) }
    func rootBytes() -> [UInt8] {
        compress(cv, block, 0, len, flags | ROOT)[0..<8].flatMap { w in (0..<4).map { UInt8(truncatingIfNeeded: w >> (8 * $0)) } }
    }
}

/// BLAKE3-256 of `data`.
public func blake3(_ data: [UInt8]) -> [UInt8] {
    var stack: [[UInt32]] = []
    var chunkIndex: UInt64 = 0
    var offset = 0
    // Every chunk but the last is merged into the stack.
    while data.count - offset > CHUNK_LEN {
        let cv = chunkOutput(data[offset..<(offset + CHUNK_LEN)], chunkIndex).chainingValue()
        var newCV = cv
        var total = chunkIndex + 1
        while total & 1 == 0 {
            newCV = parentOutput(stack.removeLast(), newCV).chainingValue()
            total >>= 1
        }
        stack.append(newCV)
        chunkIndex += 1
        offset += CHUNK_LEN
    }
    var output = chunkOutput(data[offset...], chunkIndex)
    while let left = stack.popLast() { output = parentOutput(left, output.chainingValue()) }
    return output.rootBytes()
}

private func chunkOutput(_ chunk: ArraySlice<UInt8>, _ index: UInt64) -> Output {
    var cv = IV
    var start = chunk.startIndex
    var blocks = 0
    while chunk.endIndex - start > BLOCK_LEN {
        let flags = blocks == 0 ? CHUNK_START : 0
        cv = Array(compress(cv, words(chunk[start..<(start + BLOCK_LEN)]), index, UInt32(BLOCK_LEN), flags)[0..<8])
        start += BLOCK_LEN
        blocks += 1
    }
    let last = chunk[start...]
    return Output(cv: cv, block: words(last), counter: index, len: UInt32(last.count),
                  flags: (blocks == 0 ? CHUNK_START : 0) | CHUNK_END)
}

private func parentOutput(_ left: [UInt32], _ right: [UInt32]) -> Output {
    Output(cv: IV, block: left + right, counter: 0, len: UInt32(BLOCK_LEN), flags: PARENT)
}

public func blake3Hex(_ data: ArraySlice<UInt8>) -> String {
    blake3(Array(data)).map { String(format: "%02x", $0) }.joined()
}
