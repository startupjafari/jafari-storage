package dev.jafari.storage

import java.security.MessageDigest
import java.time.ZoneOffset
import java.time.ZonedDateTime
import java.time.format.DateTimeFormatter
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

/** AWS Signature Version 4 (service s3), header and presigned forms. */
object SigV4 {
    private const val EMPTY_SHA256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    private val STAMP = DateTimeFormatter.ofPattern("yyyyMMdd'T'HHmmss'Z'")

    fun uriEncode(value: String, keepSlash: Boolean = false): String = buildString {
        for (b in value.toByteArray(Charsets.UTF_8)) {
            val c = b.toInt() and 0xff
            val ch = c.toChar()
            when {
                ch in 'A'..'Z' || ch in 'a'..'z' || ch in '0'..'9' || ch == '-' || ch == '_' || ch == '.' || ch == '~' -> append(ch)
                ch == '/' && keepSlash -> append(ch)
                else -> append('%').append("%02X".format(c))
            }
        }
    }

    private fun hex(bytes: ByteArray) = bytes.joinToString("") { "%02x".format(it) }
    fun sha256Hex(data: ByteArray): String = hex(MessageDigest.getInstance("SHA-256").digest(data))
    private fun hmac(key: ByteArray, data: String): ByteArray =
        Mac.getInstance("HmacSHA256").apply { init(SecretKeySpec(key, "HmacSHA256")) }.doFinal(data.toByteArray())

    fun canonicalQuery(params: List<Pair<String, String>>): String =
        params.map { uriEncode(it.first) to uriEncode(it.second) }
            .sortedWith(compareBy({ it.first }, { it.second }))
            .joinToString("&") { "${it.first}=${it.second}" }

    data class Signed(val headers: Map<String, String>, val query: String)

    fun sign(
        method: String, host: String, path: String, query: List<Pair<String, String>>, body: ByteArray,
        accessKey: String, secretKey: String, region: String = "us-east-1",
        expiresSeconds: Long? = null, now: ZonedDateTime = ZonedDateTime.now(ZoneOffset.UTC),
    ): Signed {
        val stamp = now.withZoneSameInstant(ZoneOffset.UTC).format(STAMP)
        val date = stamp.substring(0, 8)
        val scope = "$date/$region/s3/aws4_request"
        val params = query.toMutableList()
        val headers = sortedMapOf("host" to host)
        val payload: String
        if (expiresSeconds != null) {
            payload = "UNSIGNED-PAYLOAD"
            params += listOf(
                "X-Amz-Algorithm" to "AWS4-HMAC-SHA256",
                "X-Amz-Credential" to "$accessKey/$scope",
                "X-Amz-Date" to stamp,
                "X-Amz-Expires" to expiresSeconds.toString(),
                "X-Amz-SignedHeaders" to "host",
            )
        } else {
            payload = if (body.isEmpty()) EMPTY_SHA256 else sha256Hex(body)
            headers["x-amz-content-sha256"] = payload
            headers["x-amz-date"] = stamp
        }
        val canonical = listOf(
            method, path, canonicalQuery(params),
            headers.entries.joinToString("") { "${it.key}:${it.value.trim()}\n" },
            headers.keys.joinToString(";"), payload,
        ).joinToString("\n")
        val toSign = listOf("AWS4-HMAC-SHA256", stamp, scope, sha256Hex(canonical.toByteArray())).joinToString("\n")
        val key = hmac(hmac(hmac(hmac("AWS4$secretKey".toByteArray(), date), region), "s3"), "aws4_request")
        val signature = hex(hmac(key, toSign))
        if (expiresSeconds != null) {
            params += "X-Amz-Signature" to signature
            return Signed(emptyMap(), canonicalQuery(params))
        }
        val out = headers.filterKeys { it != "host" }.toMutableMap()
        out["authorization"] = "AWS4-HMAC-SHA256 Credential=$accessKey/$scope, SignedHeaders=${headers.keys.joinToString(";")}, Signature=$signature"
        return Signed(out, canonicalQuery(params))
    }
}
