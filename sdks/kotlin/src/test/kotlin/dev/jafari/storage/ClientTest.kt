package dev.jafari.storage

import com.sun.net.httpserver.HttpServer
import java.net.InetSocketAddress
import java.net.URI
import java.net.URLDecoder
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertTrue

/** Request building and response handling, against a local fake server. */
class ClientTest {
    private val seen = mutableListOf<Pair<URI, String?>>()
    private val answers = ArrayDeque<Pair<Int, String>>()
    private val server = HttpServer.create(InetSocketAddress("127.0.0.1", 0), 0).apply {
        createContext("/") { exchange ->
            seen += exchange.requestURI to exchange.requestHeaders.getFirst("Authorization")
            val (status, body) = answers.removeFirst()
            val bytes = body.toByteArray()
            exchange.responseHeaders.add("content-type", "application/json")
            exchange.sendResponseHeaders(status, bytes.size.toLong())
            exchange.responseBody.use { it.write(bytes) }
        }
        start()
    }
    private val client = JafariClient("http://127.0.0.1:${server.address.port}", "AK", "SK")

    @AfterTest
    fun stop() = server.stop(0)

    private fun query(uri: URI): Map<String, String> =
        (uri.rawQuery ?: "").split("&").filter { it.isNotEmpty() }.associate {
            val (k, v) = it.split("=", limit = 2)
            URLDecoder.decode(k, "UTF-8") to URLDecoder.decode(v, "UTF-8")
        }

    @Test
    fun searchPageSendsFiltersAndCursor() {
        answers += 200 to """{"query":"big budget","mode":"text","next":"20.abc","results":[{"key":"a"}]}"""
        val page = client.searchPage("big budget", bucket = "b", mode = "keyword", limit = 20, intent = "document", after = "0.abc")
        assertEquals("20.abc", page.next)
        assertEquals("a", page.results.single().getString("key"))
        val (uri, auth) = seen.single()
        assertEquals("/jtp/v1/search", uri.path)
        assertEquals(
            mapOf("q" to "big budget", "bucket" to "b", "mode" to "keyword", "intent" to "document", "limit" to "20", "after" to "0.abc"),
            query(uri),
        )
        assertTrue(auth!!.startsWith("AWS4-HMAC-SHA256 Credential=AK/"), auth)
    }

    @Test
    fun searchAllFollowsCursors() {
        answers += 200 to """{"results":[{"key":"a"},{"key":"b"}],"next":"2.f"}"""
        answers += 200 to """{"results":[{"key":"c"}],"next":null}"""
        assertEquals(listOf("a", "b", "c"), client.searchAll("q", limit = 2).map { it.getString("key") })
        assertEquals(null, query(seen[0].first)["after"])
        assertEquals("2.f", query(seen[1].first)["after"])
    }

    @Test
    fun objectHealthAddressesTheObject() {
        answers += 200 to """{"status":"healthy","readable":true}"""
        answers += 404 to """{"error":{"code":"NoSuchKey","message":"no such key","requestId":"R1","retryable":false}}"""
        assertEquals("healthy", client.objectHealth("b", "dir/a b.txt", "v1").getString("status"))
        assertEquals("/jtp/v1/health/b/dir/a%20b.txt", seen[0].first.rawPath)
        assertEquals(mapOf("versionId" to "v1"), query(seen[0].first))
        val err = assertFailsWith<JafariException> { client.objectHealth("b", "gone") }
        assertEquals(404, err.status)
        assertEquals("NoSuchKey", err.code)
        assertEquals("R1", err.requestId)
    }
}
