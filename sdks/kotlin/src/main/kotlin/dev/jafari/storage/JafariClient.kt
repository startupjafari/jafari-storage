package dev.jafari.storage

import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.time.Duration
import java.util.concurrent.Callable
import java.util.concurrent.Executors
import org.bouncycastle.crypto.digests.Blake3Digest
import org.json.JSONArray
import org.json.JSONObject

class JafariException(val status: Int, val code: String, message: String, val requestId: String?, val retryable: Boolean) :
    RuntimeException("$status $code: $message")

data class WriteOptions(
    val contentType: String? = null,
    val intent: String? = null,
    val cacheControl: String? = null,
    val metadata: Map<String, String> = emptyMap(),
    val tags: Map<String, String> = emptyMap(),
) {
    fun json(): JSONObject = JSONObject().apply {
        contentType?.let { put("contentType", it) }
        intent?.let { put("intent", it) }
        cacheControl?.let { put("cacheControl", it) }
        if (metadata.isNotEmpty()) put("metadata", JSONObject(metadata))
        if (tags.isNotEmpty()) put("tags", JSONObject(tags))
    }
}

data class DeltaUpload(val etag: String, val versionId: String?, val size: Long, val chunks: Int, val uploadedChunks: Int, val uploadedBytes: Long)
data class DeltaDownload(val data: ByteArray, val versionId: String, val fetchedBytes: Long, val reusedBytes: Long)
data class PrefetchBudget(val mode: String, val bytesPerMinute: Long, val concurrency: Int, val ttlSeconds: Int)

/** One page of search results; [next] is the cursor of the following page (`null` on the last one). */
data class SearchPage(val results: List<JSONObject>, val next: String?)

/** Jafari Storage SDK for Kotlin/JVM: JTP delta transfer, resumable uploads, media, delivery. */
class JafariClient(
    endpoint: String,
    private val accessKey: String,
    private val secretKey: String,
    private val region: String = "us-east-1",
    var profile: Profile = Profile.DEFAULT,
    private val concurrency: Int = 4,
) {
    val endpoint: String = endpoint.trimEnd('/')
    private val host: String = URI(this.endpoint).let { u -> if (u.port > 0) "${u.host}:${u.port}" else u.host }
    private val http: HttpClient = HttpClient.newBuilder().connectTimeout(Duration.ofSeconds(30)).build()

    class Response(val status: Int, val headers: Map<String, List<String>>, val body: ByteArray)

    fun request(method: String, path: String, query: List<Pair<String, String>> = emptyList(), body: ByteArray = ByteArray(0), contentType: String? = null): Response {
        val signed = SigV4.sign(method, host, path, query, body, accessKey, secretKey, region)
        val url = endpoint + path + if (signed.query.isNotEmpty()) "?${signed.query}" else ""
        val builder = HttpRequest.newBuilder(URI(url)).method(method, HttpRequest.BodyPublishers.ofByteArray(body))
        signed.headers.forEach { (k, v) -> builder.header(k, v) }
        contentType?.let { builder.header("content-type", it) }
        val response = http.send(builder.build(), HttpResponse.BodyHandlers.ofByteArray())
        if (response.statusCode() >= 300) {
            val text = String(response.body())
            val e = runCatching { JSONObject(text).getJSONObject("error") }.getOrNull()
            throw JafariException(
                response.statusCode(), e?.optString("code", "Unknown") ?: "Unknown",
                e?.optString("message", text) ?: text, e?.optString("requestId"),
                e?.optBoolean("retryable", response.statusCode() >= 500) ?: (response.statusCode() >= 500),
            )
        }
        return Response(response.statusCode(), response.headers().map(), response.body())
    }

    private fun call(method: String, path: String, query: List<Pair<String, String>> = emptyList(), json: JSONObject? = null): JSONObject {
        val body = json?.toString()?.toByteArray() ?: ByteArray(0)
        val r = request(method, path, query, body, if (json != null) "application/json" else null)
        return if (r.body.isEmpty()) JSONObject() else JSONObject(String(r.body))
    }

    private fun objectPath(prefix: String, bucket: String, key: String) = "/jtp/v1/$prefix/$bucket/${SigV4.uriEncode(key, true)}"

    // ---- minimal S3 -----------------------------------------------------
    fun createBucket(bucket: String) { request("PUT", "/$bucket") }
    fun putObject(bucket: String, key: String, data: ByteArray, contentType: String? = null) { request("PUT", "/$bucket/${SigV4.uriEncode(key, true)}", body = data, contentType = contentType) }
    fun getObject(bucket: String, key: String): ByteArray = request("GET", "/$bucket/${SigV4.uriEncode(key, true)}").body

    // ---- discovery, media -----------------------------------------------
    fun capabilities(): JSONObject = call("GET", "/jtp/v1/capabilities")
    fun intents(): JSONObject = call("GET", "/jtp/v1/intents")
    fun manifest(bucket: String, key: String): JSONObject = call("GET", objectPath("manifests", bucket, key))

    /** A presigned adaptive-delivery URL. */
    fun deliveryUrl(bucket: String, key: String, width: Int? = null, dpr: Double? = null, formats: List<String> = emptyList(),
                    variant: String? = null, versionId: String? = null, expiresSeconds: Long = 3600): String {
        val q = buildList {
            width?.let { add("w" to it.toString()) }
            dpr?.let { add("dpr" to it.toString()) }
            if (formats.isNotEmpty()) add("formats" to formats.joinToString(","))
            variant?.let { add("variant" to it) }
            versionId?.let { add("versionId" to it) }
        }
        val path = objectPath("delivery", bucket, key)
        val signed = SigV4.sign("GET", host, path, q, ByteArray(0), accessKey, secretKey, region, expiresSeconds)
        return "$endpoint$path?${signed.query}"
    }

    fun prefetchBudget(): PrefetchBudget = call("GET", "/jtp/v1/prefetch").let {
        PrefetchBudget(it.getString("mode"), it.getLong("bytesPerMinute"), it.getInt("concurrency"), it.getInt("ttlSeconds"))
    }

    /** Full-text, semantic or hybrid search over the buckets the caller may list: one page of results. */
    fun search(q: String, bucket: String? = null, prefix: String? = null, mode: String? = null, limit: Int? = null,
               type: String? = null, intent: String? = null, after: String? = null): List<JSONObject> =
        searchPage(q, bucket, prefix, mode, limit, type, intent, after).results

    /**
     * One page of a search. [mode] is `text` (alias `keyword`), `semantic` or `hybrid`; [type] a content-type
     * prefix; pass [SearchPage.next] as [after] for the following page.
     */
    fun searchPage(q: String, bucket: String? = null, prefix: String? = null, mode: String? = null, limit: Int? = null,
                   type: String? = null, intent: String? = null, after: String? = null): SearchPage {
        val query = mutableListOf("q" to q)
        bucket?.let { query += "bucket" to it }
        prefix?.let { query += "prefix" to it }
        mode?.let { query += "mode" to it }
        type?.let { query += "type" to it }
        intent?.let { query += "intent" to it }
        limit?.let { query += "limit" to it.toString() }
        after?.let { query += "after" to it }
        val page = call("GET", "/jtp/v1/search", query)
        val results = page.getJSONArray("results")
        return SearchPage((0 until results.length()).map { results.getJSONObject(it) }, page.optString("next").ifEmpty { null })
    }

    /** Every result of a search, page by page (up to the server's `maxResults`). */
    fun searchAll(q: String, bucket: String? = null, prefix: String? = null, mode: String? = null, limit: Int? = null,
                  type: String? = null, intent: String? = null): List<JSONObject> {
        val all = mutableListOf<JSONObject>()
        var after: String? = null
        do {
            val page = searchPage(q, bucket, prefix, mode, limit, type, intent, after)
            all += page.results
            after = page.next
        } while (after != null)
        return all
    }

    /** The health passport of an object: status, verification, copies (JTP-SPEC §13). */
    fun objectHealth(bucket: String, key: String, versionId: String? = null): JSONObject =
        call("GET", objectPath("health", bucket, key), versionId?.let { listOf("versionId" to it) } ?: emptyList())

    // ---- delta transfer ---------------------------------------------------
    private fun <T> parallel(items: List<T>, fn: (T) -> Unit) {
        if (items.isEmpty()) return
        val pool = Executors.newFixedThreadPool(concurrency.coerceAtLeast(1))
        try {
            items.map { item -> pool.submit(Callable { fn(item) }) }.forEach { it.get() }
        } finally {
            pool.shutdown()
        }
    }

    fun uploadDelta(bucket: String, key: String, data: ByteArray, options: WriteOptions = WriteOptions()): DeltaUpload {
        val cuts = Cdc.chunks(data, profile)
        val refs = cuts.map { (o, l) -> blake3Hex(data, o, l) to l }
        val chunksJson = JSONArray(refs.map { JSONObject(mapOf("hash" to it.first, "size" to it.second)) })
        var attempt = 0
        while (true) {
            attempt++
            val missing = call("POST", "/jtp/v1/chunks/query", json = JSONObject(mapOf("bucket" to bucket, "key" to key, "chunks" to chunksJson)))
                .getJSONArray("missing").map { (it as Number).toInt() }
            val seen = HashSet<String>()
            val todo = missing.filter { seen.add(refs[it].first) }
            parallel(todo) { i ->
                val (o, l) = cuts[i]
                request("PUT", "/jtp/v1/chunks/${refs[i].first}", listOf("bucket" to bucket, "key" to key), data.copyOfRange(o, o + l))
            }
            val body = options.json().put("bucket", bucket).put("key", key).put("chunks", chunksJson)
            try {
                val done = call("POST", "/jtp/v1/delta/commit", json = body)
                return DeltaUpload(
                    done.getString("etag"), done.optString("versionId").ifEmpty { null }, done.getLong("size"),
                    refs.size, todo.size, todo.sumOf { refs[it].second.toLong() },
                )
            } catch (e: JafariException) {
                if (e.code != "InvalidPart" || attempt >= 3) throw e
            }
        }
    }

    fun downloadDelta(bucket: String, key: String, local: ByteArray = ByteArray(0)): DeltaDownload {
        val manifest = call("GET", objectPath("delta", bucket, key))
        val versionId = manifest.getString("versionId")
        val have = HashMap<String, ByteArray>()
        for ((o, l) in Cdc.chunks(local, profile)) have[blake3Hex(local, o, l)] = local.copyOfRange(o, o + l)
        val wanted = manifest.getJSONArray("chunks").map { (it as JSONObject).getString("hash") }
        val fetch = wanted.filter { it !in have }.distinct()
        val fetched = java.util.concurrent.ConcurrentHashMap<String, ByteArray>()
        parallel(fetch) { h ->
            val bytes = request("GET", "/jtp/v1/chunks/$h", listOf("bucket" to bucket, "key" to key, "versionId" to versionId)).body
            check(blake3Hex(bytes, 0, bytes.size) == h) { "chunk $h failed verification" }
            fetched[h] = bytes
        }
        have.putAll(fetched)
        val out = java.io.ByteArrayOutputStream(manifest.getLong("size").toInt())
        wanted.forEach { out.write(have.getValue(it)) }
        val data = out.toByteArray()
        check(data.size.toLong() == manifest.getLong("size")) { "assembled object has the wrong size" }
        val fetchedBytes = fetched.values.sumOf { it.size.toLong() }
        return DeltaDownload(data, versionId, fetchedBytes, data.size - fetchedBytes)
    }

    // ---- resumable uploads ------------------------------------------------
    fun resumable(bucket: String, key: String, options: WriteOptions = WriteOptions()): ResumableUpload {
        val created = call("POST", "/jtp/v1/uploads", json = options.json().put("bucket", bucket).put("key", key))
        return ResumableUpload(this, created.getString("uploadId"), created.getInt("partSize"))
    }

    fun resume(uploadId: String, partSize: Int) = ResumableUpload(this, uploadId, partSize)

    class ResumableUpload(private val client: JafariClient, val id: String, val partSize: Int) {
        fun received(): List<Int> =
            client.call("GET", "/jtp/v1/uploads/$id").getJSONArray("parts").map { (it as JSONObject).getInt("partNumber") }

        fun part(number: Int, data: ByteArray) { client.request("PUT", "/jtp/v1/uploads/$id/parts/$number", body = data) }

        /** Upload everything not yet received, then complete. */
        fun upload(data: ByteArray): JSONObject {
            val done = received().toSet()
            var n = 1
            var o = 0
            while (o < data.size) {
                if (n !in done) part(n, data.copyOfRange(o, minOf(o + partSize, data.size)))
                n++
                o += partSize
            }
            return complete()
        }

        fun complete(): JSONObject = client.call("POST", "/jtp/v1/uploads/$id/complete", json = JSONObject())
        fun abort() { client.request("DELETE", "/jtp/v1/uploads/$id") }
    }

    companion object {
        fun blake3Hex(data: ByteArray, offset: Int, length: Int): String {
            val d = Blake3Digest(256)
            d.update(data, offset, length)
            val out = ByteArray(32)
            d.doFinal(out, 0)
            return out.joinToString("") { "%02x".format(it) }
        }
    }
}
