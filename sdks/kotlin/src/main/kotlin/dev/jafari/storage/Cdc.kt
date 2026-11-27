package dev.jafari.storage

/**
 * JTP FastCDC v1 — identical boundaries to every other Jafari SDK
 * (see sdks/rust/src/cdc.rs for the normative description).
 */
data class Profile(val min: Int, val avg: Int, val max: Int) {
    init {
        require(avg > 0 && avg and (avg - 1) == 0 && min < avg && avg < max) { "avg must be a power of two and min < avg < max" }
    }

    companion object {
        val DEFAULT = Profile(256 * 1024, 1024 * 1024, 4 * 1024 * 1024)
    }
}

object Cdc {
    const val GEAR_SEED: Long = 0x4A61666172694344L

    fun splitMix64(state: LongArray): Long {
        state[0] += -0x61c8864680b583ebL // 0x9E3779B97F4A7C15
        var z = state[0]
        z = (z xor (z ushr 30)) * -0x40a7b892e31b1a47L // 0xBF58476D1CE4E5B9
        z = (z xor (z ushr 27)) * -0x6b2fb644ecceee15L // 0x94D049BB133111EB
        return z xor (z ushr 31)
    }

    val gear: LongArray = LongArray(256).also { t ->
        val s = longArrayOf(GEAR_SEED)
        for (i in 0 until 256) t[i] = splitMix64(s)
    }

    /** Length of the chunk starting at data[start]. */
    fun cut(data: ByteArray, start: Int, end: Int, p: Profile = Profile.DEFAULT): Int {
        val n = end - start
        if (n <= p.min) return n
        val bits = Integer.numberOfTrailingZeros(p.avg)
        val maskS = -1L shl (64 - (bits + 1))
        val maskL = -1L shl (64 - (bits - 1))
        val stop = minOf(n, p.max)
        val normal = minOf(n, p.avg)
        var h = 0L
        var i = p.min
        while (i < normal) {
            h = (h shl 1) + gear[data[start + i].toInt() and 0xff]
            if (h and maskS == 0L) return i + 1
            i++
        }
        while (i < stop) {
            h = (h shl 1) + gear[data[start + i].toInt() and 0xff]
            if (h and maskL == 0L) return i + 1
            i++
        }
        return stop
    }

    /** Chunk boundaries as (offset, length). */
    fun chunks(data: ByteArray, p: Profile = Profile.DEFAULT): List<Pair<Int, Int>> {
        val out = ArrayList<Pair<Int, Int>>()
        var o = 0
        while (o < data.size) {
            val l = cut(data, o, data.size, p)
            out += o to l
            o += l
        }
        return out
    }

    /** Deterministic test data (little-endian SplitMix64 words). */
    fun testData(seed: Long, length: Int): ByteArray {
        val out = ByteArray(length)
        val s = longArrayOf(seed)
        var i = 0
        while (i < length) {
            var v = splitMix64(s)
            for (j in 0 until 8) {
                if (i + j < length) out[i + j] = (v and 0xff).toByte()
                v = v ushr 8
            }
            i += 8
        }
        return out
    }
}
