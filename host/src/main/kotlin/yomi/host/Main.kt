package yomi.host

import android.app.Application
import android.content.Context
import eu.kanade.tachiyomi.network.BrowserFetch
import eu.kanade.tachiyomi.network.CloudflareChallengeException
import eu.kanade.tachiyomi.network.GET
import eu.kanade.tachiyomi.network.NetworkHelper
import eu.kanade.tachiyomi.network.awaitSuccess
import okio.buffer
import okio.sink
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import uy.kohesive.injekt.api.get
import eu.kanade.tachiyomi.source.CatalogueSource
import eu.kanade.tachiyomi.source.Source
import eu.kanade.tachiyomi.source.SourceFactory
import eu.kanade.tachiyomi.source.model.MangasPage
import eu.kanade.tachiyomi.source.model.Page
import eu.kanade.tachiyomi.source.model.SChapter
import eu.kanade.tachiyomi.source.model.SManga
import eu.kanade.tachiyomi.source.model.UpdateStrategy
import eu.kanade.tachiyomi.source.online.HttpSource
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.float
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.addSingleton
import uy.kohesive.injekt.api.addSingletonFactory
import java.io.File
import java.io.FileDescriptor
import java.io.FileOutputStream
import java.io.PrintStream
import java.net.URLClassLoader
import java.security.MessageDigest
import java.util.concurrent.ConcurrentHashMap
import java.util.jar.JarFile

/** Extension host. One JSON request per line on stdin, one reply per line on stdout, in any order. */
fun main(args: Array<String>) {
    Protocol.out = PrintStream(FileOutputStream(FileDescriptor.out), true, Charsets.UTF_8)
    System.setOut(System.err) // anything an extension prints must not corrupt the protocol

    Context.setDataDir(File(args.getOrNull(0) ?: System.getenv("NANO_HOST_DATA") ?: "${System.getProperty("user.home")}/.yomi-host"))
    val app = Application()
    downloadsDir().deleteRecursively() // leftovers from a run that crashed before the app read them
    val json = Json { ignoreUnknownKeys = true; explicitNulls = false }
    Injekt.addSingleton<Application>(app)
    Injekt.addSingleton(NetworkHelper(app))
    Injekt.addSingleton(json)
    // Mihon provides these too, and extensions fetch them by type (MANGA Plus needs ProtoBuf).
    Injekt.addSingleton<kotlinx.serialization.protobuf.ProtoBuf>(kotlinx.serialization.protobuf.ProtoBuf)

    val host = Host()
    val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    runBlocking {
        // readLine() uses the system charset, which isn't UTF-8 on Windows before Java 18.
        val input = System.`in`.bufferedReader(Charsets.UTF_8)
        generateSequence(input::readLine).forEach { line ->
            if (line.isBlank()) return@forEach
            // Events from the app's web views aren't requests.
            if (line.contains("\"wvEvent\"")) {
                runCatching { WebViews.onEvent(Json.parseToJsonElement(line).jsonObject) }.onFailure { it.printStackTrace() }
                return@forEach
            }
            scope.launch {
                val reply = try {
                    val req = Json.parseToJsonElement(line).jsonObject
                    val id = req["id"] ?: JsonNull
                    try {
                        buildJsonObject { put("id", id); put("result", host.handle(req)) }
                    } catch (e: Throwable) {
                        buildJsonObject {
                            put("id", id)
                            // Wrappers like ExceptionInInitializerError hide the real reason, so report the whole chain.
                            put("error", generateSequence(e) { it.cause }.joinToString(" <- ") { "${it::class.java.name}: ${it.message}" })
                            e.printStackTrace()
                            System.err.println(android.util.Log.RULE)
                            // Extensions may wrap it, so look through the cause chain.
                            generateSequence(e) { it.cause }.filterIsInstance<CloudflareChallengeException>().firstOrNull()?.let {
                                put("challenge", buildJsonObject { put("url", it.url); put("userAgent", it.userAgent) })
                            }
                        }
                    }
                } catch (e: Exception) {
                    buildJsonObject { put("id", JsonNull); put("error", "bad request: ${e.message}") }
                }
                Protocol.send(reply.toString())
            }
        }
        // stdin closed, so the app's gone. Let requests reply, then exit, since OkHttp's threads keep the JVM alive.
        kotlinx.coroutines.withTimeoutOrNull(10_000) {
            scope.coroutineContext[kotlinx.coroutines.Job]!!.children.forEach { it.join() }
        }
    }
    kotlin.system.exitProcess(0)
}


class Host {
    /** Manga `Source`s and anime `AnimeSource`s, keyed by id as a decimal string. */
    private val sources = ConcurrentHashMap<String, Any>()
    private val instantiateLock = Any()
    private val httpServers = ConcurrentHashMap<Long, eu.kanade.tachiyomi.animesource.model.HttpServer>()

    suspend fun handle(req: JsonObject): JsonElement {
        fun str(k: String) = req[k]?.jsonPrimitive?.content ?: throw IllegalArgumentException("missing '$k'")
        fun source(): Any = sources[str("source")] ?: throw IllegalArgumentException("unknown source ${str("source")}")
        fun page() = req["page"]?.jsonPrimitive?.int ?: 1

        return when (str("op")) {
            "load" -> JsonArray(load(File(str("jar")), str("signingKey")).map { sourceJson(it) })
            "popular" -> when (val src = source()) {
                is eu.kanade.tachiyomi.animesource.AnimeSource ->
                    AnimesPageToJson(src.getPopularAnime(page()))
                is Source -> src.getPopularManga(page()).toJson()
                else -> throw IllegalArgumentException("unknown source kind")
            }
            "latest" -> when (val src = source()) {
                is eu.kanade.tachiyomi.animesource.AnimeSource ->
                    AnimesPageToJson(src.getLatestUpdates(page()))
                is Source -> src.getLatestUpdates(page()).toJson()
                else -> throw IllegalArgumentException("unknown source kind")
            }
            "filters" -> when (val src = source()) {
                is eu.kanade.tachiyomi.animesource.AnimeSource -> src.getFilterList().toJson()
                is Source -> src.getFilterList().toJson()
                else -> throw IllegalArgumentException("unknown source kind")
            }
            // Filters come back in the shape "filters" returned and are applied to a fresh list.
            "search" -> when (val src = source()) {
                is eu.kanade.tachiyomi.animesource.AnimeSource -> {
                    val filters = src.getFilterList()
                    (req["filters"] as? JsonArray)?.let { filters.applyJson(it) }
                    val query = req["query"]?.jsonPrimitive?.content ?: ""
                    val found = src.getSearchAnime(page(), query, filters)
                    // Sites keep titles with a straight or a curly apostrophe, so try the other when nothing matches.
                    val retried = otherApostrophe(query)?.takeIf { page() == 1 && found.animes.isEmpty() }
                        ?.let { src.getSearchAnime(1, it, filters) } ?: found
                    AnimesPageToJson(retried)
                }
                is Source -> {
                    val filters = src.getFilterList()
                    (req["filters"] as? JsonArray)?.let { filters.applyJson(it) }
                    val query = req["query"]?.jsonPrimitive?.content ?: ""
                    val found = src.getSearchManga(page(), query, filters)
                    // Sites keep titles with a straight or a curly apostrophe, so try the other when nothing matches.
                    val retried = otherApostrophe(query)?.takeIf { page() == 1 && found.mangas.isEmpty() }
                        ?.let { src.getSearchManga(1, it, filters) } ?: found
                    retried.toJson()
                }
                else -> throw IllegalArgumentException("unknown source kind")
            }
            "update" -> when (val src = source()) {
                is eu.kanade.tachiyomi.animesource.AnimeSource -> {
                    val input = animeFrom(req["manga"]!!.jsonObject)
                    val existing = req["chapters"]?.jsonArray?.map { episodeFrom(it.jsonObject) } ?: emptyList()
                    val needsDetails = req["needsDetails"]?.jsonPrimitive?.booleanOrNull ?: true
                    val needsEpisodes = req["needsChapters"]?.jsonPrimitive?.booleanOrNull ?: true
                    val (details, episodes) = fetchAnimeUpdate(src, input, existing, needsDetails, needsEpisodes)
                    buildJsonObject {
                        put("manga", AnimeSourceToJson(details))
                        put("chapters", JsonArray(episodes.map { SEpisodeToJson(it) }))
                    }
                }
                is Source -> {
                    val input = mangaFrom(req["manga"]!!.jsonObject)
                    val u = src.getMangaUpdate(
                        input,
                        req["chapters"]?.jsonArray?.map { chapterFrom(it.jsonObject) } ?: emptyList(),
                        req["needsDetails"]?.jsonPrimitive?.booleanOrNull ?: true,
                        req["needsChapters"]?.jsonPrimitive?.booleanOrNull ?: true,
                    )
                    buildJsonObject {
                        // Like Mihon, keep the series' own URL and title when the details leave them out.
                        if (runCatching { u.manga.url }.isFailure) u.manga.url = input.url
                        if (runCatching { u.manga.title }.isFailure) u.manga.title = input.title
                        put("manga", u.manga.toJson())
                        put("chapters", JsonArray(u.chapters.map { it.toJson() }))
                    }
                }
                else -> throw IllegalArgumentException("unknown source kind")
            }
            "pages" -> when (val src = source()) {
                is Source -> JsonArray(src.getPageList(chapterFrom(req["chapter"]!!.jsonObject)).map { it.toJson() })
                else -> throw IllegalArgumentException("anime sources have no pages; ask for videos")
            }
            // The playable links of an episode, with the headers a player needs to fetch them.
            "videos" -> {
                val src = source() as? eu.kanade.tachiyomi.animesource.AnimeSource
                    ?: throw IllegalArgumentException("not an anime source")
                val episode = episodeFrom(req["episode"]!!.jsonObject)
                JsonArray(resolveEpisodeVideos(src, episode, httpServers).mapIndexed { i, v -> VideoToJson(v, i) })
            }
            // Downloads through the source's client so its interceptors (decryption, auth) run, then replies with the file path.
            "download" -> {
                val (client, request) = when (val src = source()) {
                    // Covers and page downloads for manga.
                    is HttpSource -> {
                        val request = (req["page"] as? JsonObject)?.let { p ->
                            val page = Page(p["index"]!!.jsonPrimitive.int, p.s("url") ?: "", p.s("imageUrl"))
                            if (page.imageUrl == null) page.imageUrl = src.getImageUrl(page)
                            src.hostImageRequest(page)
                        } ?: GET(str("url"), src.headers)
                        src.client to request
                    }
                    // Anime sources only ever download covers here.
                    is eu.kanade.tachiyomi.animesource.online.AnimeHttpSource -> src.client to GET(str("url"), src.headers)
                    else -> throw IllegalArgumentException("not a network source")
                }
                val file = File.createTempFile("img", ".bin", downloadsDir())
                try {
                    client.newCall(request).awaitSuccess().use { res ->
                        file.sink().buffer().use { it.writeAll(res.body.source()) }
                    }
                } catch (e: Throwable) {
                    file.delete()
                    throw e
                }
                JsonPrimitive(file.path)
            }
            "setCookies" -> {
                val url = str("url").toHttpUrl()
                Injekt.get<NetworkHelper>().cookieJar.add(url, req["cookies"]!!.jsonArray.map { it.jsonPrimitive.content })
                JsonPrimitive(true)
            }
            // A browser with this user agent passed the challenge, so use it for the site from now on.
            "setUserAgent" -> {
                Injekt.get<NetworkHelper>().userAgents.set(str("url").toHttpUrl().host, str("userAgent"))
                JsonPrimitive(true)
            }
            // The site refuses OkHttp even with the browser's cookies, so its requests go through a browser view.
            "browserOnly" -> {
                BrowserFetch.add(str("url").toHttpUrl().host)
                JsonPrimitive(true)
            }
            "settings" -> settingsOf(source())
            "setSetting" -> setSetting(source(), str("key"), req["value"] ?: JsonNull)
            "cookies" -> JsonArray(
                str("url").toHttpUrlOrNull()
                    ?.let { Injekt.get<NetworkHelper>().cookieJar.loadForRequest(it) }
                    .orEmpty()
                    .map { JsonPrimitive("${it.name}=${it.value}") },
            )
            else -> throw IllegalArgumentException("unknown op")
        }
    }

    private fun load(archive: File, signingKey: String): List<Any> {
        val isApk = archive.name.endsWith(".apk", ignoreCase = true)
        val manifest = if (isApk) {
            ApkLoader.verifySignature(archive, signingKey)
            ApkLoader.readManifest(archive)
        } else {
            val bytes = JarFile(archive, true).use { jf ->
                val signers = mutableSetOf<String>()
                val seenCerts = HashSet<java.security.cert.Certificate>()
                val buf = ByteArray(8192)
                for (entry in jf.entries()) {
                    if (entry.isDirectory || entry.name.startsWith("META-INF/")) continue
                    jf.getInputStream(entry).use { while (it.read(buf) >= 0) {} } // reading verifies the entry's digest
                    val certs = entry.codeSigners?.map { it.signerCertPath.certificates.first() }
                        ?: throw SecurityException("unsigned entry ${entry.name}")
                    for (cert in certs) {
                        if (seenCerts.add(cert)) signers += sha256(cert.encoded)
                    }
                }
                if (signers != setOf(signingKey.lowercase())) throw SecurityException("signer $signers does not match $signingKey")
                jf.getInputStream(jf.getEntry("AndroidManifest.xml") ?: throw IllegalArgumentException("no AndroidManifest.xml"))
                    .use { it.readAllBytes() }
            }
            ApkLoader.parseManifest(bytes)
        }
        val jar = if (isApk) ApkLoader.convertToJar(archive, Application().cacheDir) else ApkLoader.patchJar(archive, Application().cacheDir)
        val loader = URLClassLoader(arrayOf(jar.toURI().toURL()), Host::class.java.classLoader)
        val list: List<Any> = synchronized(instantiateLock) {
            manifest.classes.flatMap { name ->
                when (val obj = loader.loadClass(name).getDeclaredConstructor().newInstance()) {
                    is SourceFactory -> obj.createSources()
                    is Source -> listOf<Any>(obj)
                    is eu.kanade.tachiyomi.animesource.AnimeSourceFactory -> obj.createSources()
                    is eu.kanade.tachiyomi.animesource.AnimeSource -> listOf<Any>(obj)
                    else -> throw IllegalArgumentException("$name is not a Source")
                }
            }
        }
        list.forEach { idOf(it)?.let { id -> sources[id.toString()] = it } }
        return list
    }

    private fun sha256(b: ByteArray) =
        java.util.HexFormat.of().formatHex(MessageDigest.getInstance("SHA-256").digest(b))
}

private fun idOf(source: Any): Long? = when (source) {
    is Source -> source.id
    is eu.kanade.tachiyomi.animesource.AnimeSource -> source.id
    else -> null
}

/** A loaded source as JSON for the app. Anime sources carry an "anime" flag. */
private fun sourceJson(source: Any): JsonElement = when (source) {
    is eu.kanade.tachiyomi.animesource.AnimeSource -> buildJsonObject {
        put("id", source.id.toString())
        put("name", source.name)
        put("anime", true)
        put("lang", (source as? eu.kanade.tachiyomi.animesource.AnimeCatalogueSource)?.lang ?: "")
        put("supportsLatest", source.supportsLatest)
        (source as? eu.kanade.tachiyomi.animesource.online.AnimeHttpSource)?.let { put("baseUrl", it.baseUrl) }
    }
    is Source -> source.toJson()
    else -> throw IllegalArgumentException("unknown source kind")
}

private fun downloadsDir() = File(Application().cacheDir, "downloads").apply { mkdirs() }

private fun Source.toJson() = buildJsonObject {
    put("id", id.toString())
    put("name", name)
    put("lang", (this@toJson as? CatalogueSource)?.lang ?: "")
    put("supportsLatest", supportsLatest)
    (this@toJson as? HttpSource)?.let { put("baseUrl", it.baseUrl) }
}

private fun MangasPage.toJson() = buildJsonObject {
    put("mangas", JsonArray(mangas.map { it.toJson() }))
    put("hasNextPage", hasNextPage)
}

private fun SManga.toJson() = buildJsonObject {
    put("url", runCatching { url }.getOrNull())
    put("title", runCatching { title }.getOrNull())
    put("thumbnailUrl", thumbnail_url)
    put("artist", artist)
    put("author", author)
    put("description", description)
    put("genre", genre)
    put("status", status)
    put("updateStrategy", update_strategy.name)
    put("initialized", initialized)
    put("memo", memo)
}

private fun SChapter.toJson() = buildJsonObject {
    put("url", runCatching { url }.getOrNull())
    put("name", runCatching { name }.getOrNull())
    put("chapterNumber", chapter_number)
    put("scanlator", scanlator)
    put("dateUpload", date_upload)
    put("memo", memo)
}

private fun Page.toJson() = buildJsonObject {
    put("index", index)
    put("url", url)
    put("imageUrl", imageUrl)
}

private fun JsonObject.s(k: String) = (this[k] as? JsonPrimitive)?.takeIf { it !is JsonNull }?.content

private fun mangaFrom(o: JsonObject) = SManga.create().apply {
    url = o.s("url") ?: throw IllegalArgumentException("manga.url")
    title = o.s("title") ?: ""
    thumbnail_url = o.s("thumbnailUrl")
    artist = o.s("artist")
    author = o.s("author")
    description = o.s("description")
    genre = o.s("genre")
    status = o["status"]?.jsonPrimitive?.int ?: 0
    update_strategy = o.s("updateStrategy")?.let(UpdateStrategy::valueOf) ?: UpdateStrategy.ALWAYS_UPDATE
    initialized = o["initialized"]?.jsonPrimitive?.boolean ?: false
    (o["memo"] as? JsonObject)?.let { memo = it }
}

private fun chapterFrom(o: JsonObject) = SChapter.create().apply {
    url = o.s("url") ?: throw IllegalArgumentException("chapter.url")
    name = o.s("name") ?: ""
    chapter_number = o["chapterNumber"]?.jsonPrimitive?.float ?: -1f
    scanlator = o.s("scanlator")
    date_upload = o["dateUpload"]?.jsonPrimitive?.long ?: 0
    (o["memo"] as? JsonObject)?.let { memo = it }
}

internal fun otherApostrophe(query: String) = when {
    '\'' in query -> query.replace('\'', '\u2019')
    '\u2019' in query -> query.replace('\u2019', '\'')
    else -> null
}
