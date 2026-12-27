package eu.kanade.tachiyomi.network

import android.app.Application
import android.webkit.JavascriptInterface
import android.webkit.WebView
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import okhttp3.Headers
import okhttp3.MediaType.Companion.toMediaTypeOrNull
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import okio.Buffer
import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.get
import yomi.host.WebViews
import java.io.IOException
import java.util.Base64
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicInteger

/** Whether the page is a check, loading or through. */
private const val STATE_JS = """(() => {
  const check = /just a moment|attention required|un instant/i.test(document.title || '')
    || !!document.querySelector('#challenge-form, #challenge-running, #challenge-stage, #cf-challenge-running, [name="cf-turnstile-response"]');
  if (check) return 'check';
  // A picture has no words, and a check is always a page.
  const loaded = document.contentType !== 'text/html' || !!document.body && document.body.innerText.trim().length > 0;
  return document.readyState === 'complete' && loaded ? 'passed' : 'loading';
})()"""

/** What a page can't set on fetch(), or must not: the browser owns these. */
private val BROWSER_HEADERS = setOf(
    "host", "user-agent", "cookie", "referer", "origin", "content-length", "accept-encoding", "connection", "keep-alive",
    "te", "trailer", "transfer-encoding", "upgrade", "via", "expect", "date", "dnt",
)

/** What fetch() gives back already decoded, so these would be wrong on the response we build. */
private val DECODED_HEADERS = setOf("content-encoding", "content-length", "transfer-encoding")

/** Seconds a hidden check gets to pass by itself. */
private const val CHECK_WAIT = 12

/** The same for a single address, since the app's own check comes next. */
private const val OPEN_WAIT = 4

/** Looks at a hidden page per second. */
private const val LOOKS = 4

/** The page went away while a request was using it. */
private class PageClosedException(origin: String) : IOException("The page for $origin closed")

/** Sites that refuse OkHttp even after the browser passes their check get their requests run as fetch() in a hidden browser view. */
object BrowserFetch {
    private val hosts = ConcurrentHashMap.newKeySet<String>()
    private val views = ConcurrentHashMap<String, Session>()
    private val nextId = AtomicInteger(1)

    /** The app allows six views in all. */
    private val opening = Semaphore(2)

    fun add(host: String) {
        hosts += host
    }

    fun handles(host: String) = host in hosts

    /** A new pass needs the site's page opened again. */
    fun reopen(host: String) {
        views.remove(host)?.close()
    }

    class Bridge(private val replies: MutableMap<Int, CompletableFuture<String>>) {
        @JavascriptInterface
        fun done(id: Int, json: String) {
            replies.remove(id)?.complete(json)
        }
    }

    /** A view that fetch() runs from once any check is over. */
    private class Session(host: String, val origin: String, start: String, wait: Int) {
        val view = WebView(Application())
        val ready = CompletableFuture<Unit>()
        val replies = ConcurrentHashMap<Int, CompletableFuture<String>>()

        /** The site turned down a fetch() from this page. */
        @Volatile var refused = false

        init {
            val userAgent = Injekt.get<NetworkHelper>().userAgents.forHost(host) ?: NetworkHelper.USER_AGENT
            view.getSettings().setUserAgentString(userAgent)
            view.addJavascriptInterface(Bridge(replies), "NanoFetch")
            view.loadUrl(start)
            Thread {
                var checks = 0
                repeat(40 * LOOKS) {
                    if (ready.isDone) return@Thread
                    val answer = CompletableFuture<String>()
                    WebViews.read(view, STATE_JS) { answer.complete(it) }
                    when (runCatching { answer.get(5, TimeUnit.SECONDS) }.getOrNull()) {
                        "\"passed\"" -> ready.complete(Unit)
                        "\"check\"" -> if (++checks == wait * LOOKS) ready.completeExceptionally(CloudflareChallengeException(start, userAgent))
                    }
                    Thread.sleep(1000L / LOOKS)
                }
                ready.completeExceptionally(IOException("$origin didn't open in the browser"))
            }.apply { isDaemon = true }.start()
        }

        fun await() {
            try {
                ready.get(60, TimeUnit.SECONDS)
            } catch (e: ExecutionException) {
                throw e.cause as? IOException ?: IOException(e)
            } catch (e: TimeoutException) {
                throw IOException("The browser didn't open $origin", e)
            }
        }

        fun close() {
            view.destroy()
            val closed = PageClosedException(origin)
            ready.completeExceptionally(closed)
            replies.values.forEach { it.completeExceptionally(closed) }
        }
    }

    fun fetch(req: Request): Response = try {
        load(req)
    } catch (e: PageClosedException) {
        // A new pass reopened the page, so ask there.
        load(req)
    }

    private fun load(req: Request): Response {
        val url = req.url
        val origin = "${url.scheme}://${url.host}" + if (url.port == okhttp3.HttpUrl.defaultPort(url.scheme)) "" else ":${url.port}"
        val session = views.computeIfAbsent(url.host) { Session(url.host, origin, "$origin/", CHECK_WAIT) }
        try {
            session.await()
        } catch (e: IOException) {
            // Kept, so the next request doesn't wait too.
            if (e !is CloudflareChallengeException) views.remove(url.host, session)
            session.close()
            throw e
        }
        if (req.method == "GET" && session.refused) return open(req, origin)
        val res = send(session, req, origin)
        if (req.method != "GET" || res.header("cf-mitigated") != "challenge") return res
        res.close()
        session.refused = true
        return open(req, origin)
    }

    /** Opens the address itself, then reads it from the cache. */
    private fun open(req: Request, origin: String): Response {
        opening.acquire()
        try {
            val page = Session(req.url.host, origin, req.url.toString(), OPEN_WAIT)
            try {
                page.await()
                return send(page, req, origin, "force-cache")
            } finally {
                page.close()
            }
        } finally {
            opening.release()
        }
    }

    private fun send(session: Session, req: Request, origin: String, cache: String = "default"): Response {
        val id = nextId.getAndIncrement()
        val reply = CompletableFuture<String>().also { session.replies[id] = it }
        try {
            if (session.view.destroyed) throw PageClosedException(origin)
            session.view.evaluateJavascript(script(id, req, origin, cache), null)
            return toResponse(req, reply.get(60, TimeUnit.SECONDS))
        } catch (e: TimeoutException) {
            throw IOException("The browser took too long to fetch ${req.url}", e)
        } catch (e: ExecutionException) {
            throw e.cause as? IOException ?: IOException(e)
        } finally {
            session.replies.remove(id)
        }
    }

    internal fun script(id: Int, req: Request, origin: String, cache: String = "default"): String {
        val headers = buildJsonObject {
            req.headers.forEach { (k, v) -> if (k.lowercase() !in BROWSER_HEADERS && !k.lowercase().startsWith("sec-") && !k.lowercase().startsWith("proxy-")) put(k, v) }
            req.body?.contentType()?.let { if (req.header("Content-Type") == null) put("Content-Type", it.toString()) }
        }
        val referrer = req.header("Referer")?.takeIf { it.startsWith("$origin/") }
        val body = req.body?.let { Base64.getEncoder().encodeToString(Buffer().also(it::writeTo).readByteArray()) }
        val bodyExpr = if (body == null) "undefined" else "Uint8Array.from(atob(${JsonPrimitive(body)}), c => c.charCodeAt(0))"
        return """(async () => {
  const send = (o) => window.NanoFetch.done($id, JSON.stringify(o));
  try {
    const r = await fetch(${JsonPrimitive(req.url.toString())}, { method: ${JsonPrimitive(req.method)}, headers: $headers, credentials: 'include', cache: '$cache', ${if (referrer != null) "referrer: ${JsonPrimitive(referrer)}, " else ""}body: $bodyExpr });
    const buf = new Uint8Array(await r.arrayBuffer());
    if (buf.length > 3000000) return send({ error: 'The response is too big to bring through the browser' });
    let s = '';
    for (let i = 0; i < buf.length; i += 0x8000) s += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
    send({ status: r.status, headers: [...r.headers], body: btoa(s) });
  } catch (e) { send({ error: String(e) }); }
})()"""
    }

    internal fun toResponse(req: Request, json: String): Response {
        val o = Json.parseToJsonElement(json).jsonObject
        o["error"]?.let { throw IOException(it.jsonPrimitive.content) }
        val headers = Headers.Builder().apply {
            o["headers"]!!.jsonArray.forEach { pair ->
                val (k, v) = pair.jsonArray.map { it.jsonPrimitive.content }
                if (k.lowercase() !in DECODED_HEADERS) add(k, v)
            }
        }.build()
        val bytes = Base64.getDecoder().decode(o["body"]!!.jsonPrimitive.content)
        return Response.Builder()
            .request(req)
            .protocol(Protocol.HTTP_1_1)
            .code(o["status"]!!.jsonPrimitive.content.toInt())
            .message("")
            .headers(headers)
            .body(bytes.toResponseBody(headers["Content-Type"]?.toMediaTypeOrNull()))
            .build()
    }
}
