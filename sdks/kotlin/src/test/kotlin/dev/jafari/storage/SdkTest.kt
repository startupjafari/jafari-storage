package dev.jafari.storage

import java.io.File
import java.net.URI
import java.net.http.HttpClient
import java.net.http.HttpRequest
import java.net.http.HttpResponse
import java.time.ZoneOffset
import java.time.ZonedDateTime
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue
import org.json.JSONObject

class SdkTest {
    @Test
    fun cdcVectors() {
        val v = JSONObject(File(System.getenv("JAFARI_VECTORS")).readText())
        assertEquals(v.getJSONArray("gear").getString(255), "%016x".format(Cdc.gear[255]))
        for (c in v.getJSONArray("cases")) {
            c as JSONObject
            val p = c.getJSONObject("profile")
            val data = Cdc.testData(c.getLong("seed"), c.getInt("length"))
            val got = Cdc.chunks(data, Profile(p.getInt("min"), p.getInt("avg"), p.getInt("max")))
            assertEquals(c.getJSONArray("lengths").map { (it as Number).toInt() }, got.map { it.second }, c.getString("name"))
            assertEquals(c.getJSONArray("blake3").map { it as String }, got.map { (o, l) -> JafariClient.blake3Hex(data, o, l) })
        }
    }

    @Test
    fun presignMatchesAwsExample() {
        val s = SigV4.sign(
            "GET", "examplebucket.s3.amazonaws.com", "/test.txt", emptyList(), ByteArray(0),
            "AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "us-east-1",
            86400, ZonedDateTime.of(2013, 5, 24, 0, 0, 0, 0, ZoneOffset.UTC),
        )
        assertTrue("X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404" in s.query, s.query)
    }

    @Test
    fun endToEnd() {
        val endpoint = System.getenv("JAFARI_ENDPOINT") ?: return
        val c = JafariClient(endpoint, System.getenv("JAFARI_ACCESS_KEY"), System.getenv("JAFARI_SECRET_KEY"), profile = Profile(4096, 16384, 65536))
        assertTrue(c.capabilities().getJSONObject("features").getBoolean("deltaTransfer"))
        val bucket = "kt-${System.currentTimeMillis()}"
        c.createBucket(bucket)
        val v1 = Cdc.testData(51, 800_000)
        val first = c.uploadDelta(bucket, "doc.bin", v1)
        assertEquals(first.chunks, first.uploadedChunks)
        val v2 = v1.copyOf().also { it.fill(5, 300_000, 300_040) }
        val second = c.uploadDelta(bucket, "doc.bin", v2, WriteOptions(contentType = "application/octet-stream"))
        assertTrue(second.uploadedChunks <= 2, second.toString())
        assertContentEquals(v2, c.getObject(bucket, "doc.bin"))
        val down = c.downloadDelta(bucket, "doc.bin", v1)
        assertContentEquals(v2, down.data)
        assertTrue(down.fetchedBytes < 200_000)

        val data = Cdc.testData(52, 500_000)
        val up = c.resume(c.resumable(bucket, "clip.mov", WriteOptions(contentType = "video/quicktime")).id, 200_000)
        up.part(1, data.copyOfRange(0, 200_000))
        assertEquals(listOf(1), up.received())
        assertEquals(data.size, up.upload(data).getInt("size"))
        assertContentEquals(data, c.getObject(bucket, "clip.mov"))

        c.putObject(bucket, "a b.txt", "hello".toByteArray(), "text/plain")
        val r = HttpClient.newHttpClient().send(HttpRequest.newBuilder(URI(c.deliveryUrl(bucket, "a b.txt"))).build(), HttpResponse.BodyHandlers.ofString())
        assertEquals(200, r.statusCode())
        assertEquals("hello", r.body())
        assertTrue(r.headers().firstValue("x-jafari-prefetch").isPresent)
        assertTrue(c.prefetchBudget().concurrency >= 1)

        var hits = emptyList<org.json.JSONObject>()
        for (i in 0 until 100) {
            hits = c.search("hello", bucket = bucket, mode = "text")
            if (hits.isNotEmpty()) break
            Thread.sleep(100)
        }
        assertEquals("a b.txt", hits.first().getString("key"))

        for (k in listOf("p1.txt", "p2.txt", "p3.txt")) c.putObject(bucket, "pages/$k", "paged words".toByteArray(), "text/plain")
        var all = emptyList<JSONObject>()
        for (i in 0 until 100) {
            all = c.searchAll("paged", bucket = bucket, mode = "keyword", limit = 2)
            if (all.size == 3) break
            Thread.sleep(100)
        }
        assertEquals(listOf("pages/p1.txt", "pages/p2.txt", "pages/p3.txt"), all.map { it.getString("key") }.sorted())
        val firstPage = c.searchPage("paged", bucket = bucket, mode = "text", limit = 2)
        assertEquals(2, firstPage.results.size)
        val lastPage = c.searchPage("paged", bucket = bucket, mode = "text", limit = 2, after = firstPage.next)
        assertEquals(1, lastPage.results.size)
        assertEquals(null, lastPage.next)

        assertTrue(c.capabilities().getJSONObject("features").getBoolean("objectHealth"))
        val passport = c.objectHealth(bucket, "a b.txt")
        assertEquals("healthy", passport.getString("status"))
        assertTrue(passport.getBoolean("readable"))
        assertTrue(passport.getJSONObject("copies").getInt("minimum") >= 1)
        assertEquals(404, assertFailsWith<JafariException> { c.objectHealth(bucket, "missing.txt") }.status)
    }
}
