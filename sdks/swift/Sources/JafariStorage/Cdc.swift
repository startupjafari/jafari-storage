// JTP FastCDC v1 — identical boundaries to every other Jafari SDK
// (see sdks/rust/src/cdc.rs for the normative description).

public struct Profile: Sendable, Equatable {
    public let min: Int, avg: Int, max: Int
    public init(min: Int, avg: Int, max: Int) {
        precondition(avg > 0 && avg & (avg - 1) == 0 && min < avg && avg < max, "avg must be a power of two")
        self.min = min; self.avg = avg; self.max = max
    }
    public static let `default` = Profile(min: 256 * 1024, avg: 1024 * 1024, max: 4 * 1024 * 1024)
}

public enum Cdc {
    public static let gearSeed: UInt64 = 0x4A61_6661_7269_4344

    public static func splitMix64(_ state: inout UInt64) -> UInt64 {
        state = state &+ 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        return z ^ (z >> 31)
    }

    public static let gear: [UInt64] = {
        var s = gearSeed
        return (0..<256).map { _ in splitMix64(&s) }
    }()

    /// Length of the chunk starting at `data[start]`.
    public static func cut(_ data: [UInt8], _ start: Int, _ end: Int, _ p: Profile = .default) -> Int {
        let n = end - start
        if n <= p.min { return n }
        let bits = UInt64(p.avg.trailingZeroBitCount)
        let maskS = ~UInt64(0) << (64 - (bits + 1))
        let maskL = ~UInt64(0) << (64 - (bits - 1))
        let stop = Swift.min(n, p.max), normal = Swift.min(n, p.avg)
        var h: UInt64 = 0
        var i = p.min
        return data.withUnsafeBufferPointer { buf -> Int in
            while i < normal {
                h = (h << 1) &+ gear[Int(buf[start + i])]
                if h & maskS == 0 { return i + 1 }
                i += 1
            }
            while i < stop {
                h = (h << 1) &+ gear[Int(buf[start + i])]
                if h & maskL == 0 { return i + 1 }
                i += 1
            }
            return stop
        }
    }

    /// Chunk boundaries as (offset, length).
    public static func chunks(_ data: [UInt8], _ p: Profile = .default) -> [(offset: Int, length: Int)] {
        var out: [(Int, Int)] = []
        var o = 0
        while o < data.count {
            let l = cut(data, o, data.count, p)
            out.append((o, l))
            o += l
        }
        return out.map { (offset: $0.0, length: $0.1) }
    }

    /// Deterministic test data (little-endian SplitMix64 words).
    public static func testData(seed: UInt64, length: Int) -> [UInt8] {
        var s = seed
        var out: [UInt8] = []
        out.reserveCapacity(length + 8)
        while out.count < length {
            let v = splitMix64(&s)
            for j in 0..<8 { out.append(UInt8(truncatingIfNeeded: v >> (8 * UInt64(j)))) }
        }
        return Array(out.prefix(length))
    }
}
