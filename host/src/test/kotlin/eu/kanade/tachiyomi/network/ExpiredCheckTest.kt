package eu.kanade.tachiyomi.network

import android.app.Application
import android.content.Context
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonArray
import okhttp3.OkHttpClient
import okhttp3.Request
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertThrows
import org.junit.jupiter.api.BeforeEach
import org.junit.jupiter.api.Test
import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.addSingleton
import yomi.host.Protocol
import yomi.host.WebViews
import java.io.OutputStream
import java.io.PrintStream
import java.nio.file.Files
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread

class ExpiredCheckTest {
    @Volatile private var expired = false

    /** Turns down fetch(), but not an opened address. */
    @Volatile private var refusing = false
    @Volatile private var silent = false
    private val ops = CopyOnWriteArrayList<String>()
    private val client = OkHttpClient.Builder().addInterceptor(CloudflareInterceptor()).build()

    /** Plays the app, with a site that refuses once its pass expires. */
    private val app = object : PrintStream(OutputStream.nullOutputStream()) {
        override fun println(line: String?) {
            val msg = Json.parseToJsonElement(line!!).jsonObject
            ops += msg["wv"]!!.jsonPrimitive.content
            thread(isDaemon = true) { answer(msg) }
        }
    }

    private fun answer(msg: JsonObject) {
        val view = msg["view"]!!.jsonPrimitive.int
        if (msg["wv"]!!.jsonPrimitive.content == "read") {
            WebViews.onEvent(buildJsonObject {
                put("wvEvent", "eval")
                put("view", view)
                put("cb", msg["cb"]!!)
                put("value", "\"passed\"")
            })
        }
        val id = Regex("""done\((\d+),""").find(msg["script"]?.jsonPrimitive?.content.orEmpty())?.groupValues?.get(1) ?: return
        if (silent) return
        val opened = msg["script"]!!.jsonPrimitive.content.contains("force-cache")
        val reply = if (expired || refusing && !opened) """{"status":403,"headers":[["server","cloudflare"],["cf-mitigated","challenge"]],"body":""}"""
        else """{"status":200,"headers":[],"body":""}"""
        WebViews.onEvent(buildJsonObject {
            put("wvEvent", "call")
            put("view", view)
            put("name", "NanoFetch")
            put("method", "done")
            putJsonArray("args") {
                add(JsonPrimitive(id.toInt()))
                add(JsonPrimitive(reply))
            }
        })
    }

    private fun page(url: String = "https://comics.test/1.jpg") = client.newCall(Request.Builder().url(url).build()).execute().use { it.code }

    private fun count(op: String) = ops.count { it == op }

    @BeforeEach
    fun start() {
        Context.setDataDir(Files.createTempDirectory("nano-check").toFile())
        val context = Application()
        Injekt.addSingleton<Application>(context)
        Injekt.addSingleton(NetworkHelper(context))
        Protocol.out = app
    }

    @Test
    fun anExpiredPassAsksForACheckEveryTime() {
        BrowserFetch.add("comics.test")
        assertEquals(200, page())
        repeat(2) {
            expired = true
            repeat(2) { assertThrows(CloudflareChallengeException::class.java) { page() } }
            // What the app sends once its check passes
            expired = false
            BrowserFetch.reopen("comics.test")
            assertEquals(200, page())
        }
        // Three front pages, and one try at each refused picture
        assertEquals(listOf(7, 6, 0), listOf(count("create"), count("destroy"), count("present")))
    }

    @Test
    fun aRefusedPictureIsOpenedInstead() {
        BrowserFetch.add("pictures.test")
        refusing = true
        repeat(3) { assertEquals(200, page("https://pictures.test/$it.jpg")) }
        assertEquals(listOf(4, 3), listOf(count("create"), count("destroy")))
        // Only the first picture tries fetch() before it's opened
        assertEquals(4, count("eval"))
    }

    @Test
    fun aPassLeavesOtherPagesLoading() {
        BrowserFetch.add("busy.test")
        silent = true
        val loading = CompletableFuture.supplyAsync { page("https://busy.test/1.jpg") }
        while (count("eval") == 0) Thread.sleep(10)
        silent = false
        BrowserFetch.reopen("busy.test")
        assertEquals(200, loading.get(10, TimeUnit.SECONDS))
    }
}
