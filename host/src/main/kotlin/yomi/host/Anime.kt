package yomi.host

import eu.kanade.tachiyomi.animesource.AnimeCatalogueSource
import eu.kanade.tachiyomi.animesource.AnimeSource
import eu.kanade.tachiyomi.animesource.model.AnimeFilter
import eu.kanade.tachiyomi.animesource.model.AnimeFilterList
import eu.kanade.tachiyomi.animesource.model.AnimesPage
import eu.kanade.tachiyomi.animesource.model.FetchType
import eu.kanade.tachiyomi.animesource.model.Hoster
import eu.kanade.tachiyomi.animesource.model.HttpServer
import eu.kanade.tachiyomi.animesource.model.SAnime
import eu.kanade.tachiyomi.animesource.model.SEpisode
import eu.kanade.tachiyomi.animesource.model.Track
import eu.kanade.tachiyomi.animesource.model.Video
import eu.kanade.tachiyomi.animesource.online.AnimeHttpSource
import eu.kanade.tachiyomi.animesource.online.ParsedAnimeHttpSource
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.floatOrNull
import kotlinx.serialization.json.intOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import kotlinx.serialization.json.put
import okhttp3.Response
import java.util.concurrent.ConcurrentHashMap
import kotlin.coroutines.Continuation

internal fun AnimeSourceToJson(s: SAnime) = buildJsonObject {
    put("url", runCatching { s.url }.getOrNull())
    put("title", runCatching { s.title }.getOrNull())
    put("thumbnailUrl", s.thumbnail_url)
    put("artist", s.artist)
    put("author", s.author)
    put("description", s.description)
    put("genre", s.genre)
    put("status", s.status)
    put("updateStrategy", s.update_strategy.name)
    put("fetchType", s.fetch_type.name)
    put("seasonNumber", s.season_number)
    put("initialized", s.initialized)
    put("memo", s.memo)
}

internal fun SEpisodeToJson(e: SEpisode) = buildJsonObject {
    put("url", runCatching { e.url }.getOrNull())
    put("name", runCatching { e.name }.getOrNull())
    put("chapterNumber", e.episode_number)
    put("scanlator", e.scanlator)
    put("dateUpload", e.date_upload)
    put("fillermark", e.fillermark)
    put("summary", e.summary)
    put("previewUrl", e.preview_url)
    put("memo", e.memo)
}

internal fun AnimesPageToJson(p: AnimesPage) = buildJsonObject {
    put("mangas", JsonArray(p.animes.map { AnimeSourceToJson(it) }))
    put("hasNextPage", p.hasNextPage)
}

internal fun VideoToJson(v: Video, index: Int) = buildJsonObject {
    put("index", index)
    put("url", v.url.ifEmpty { v.videoUrl })
    put("videoUrl", v.videoUrl)
    put("quality", v.videoTitle.ifEmpty { v.quality })
    put("preferred", v.preferred)
    put("headers", v.headers?.let { h ->
        buildJsonObject {
            for (name in h.names()) put(name, JsonPrimitive(h.get(name) ?: ""))
        }
    } ?: JsonNull)
    put("subtitleTracks", JsonArray(v.subtitleTracks.map { buildJsonObject { put("url", it.url); put("lang", it.lang) } }))
    put("audioTracks", JsonArray(v.audioTracks.map { buildJsonObject { put("url", it.url); put("lang", it.lang) } }))
    put("mpvArgs", JsonArray(v.mpvArgs.map { (k, arg) -> JsonArray(listOf(JsonPrimitive(k), JsonPrimitive(arg))) }))
}

internal fun animeFrom(o: JsonObject) = SAnime.create().apply {
    url = o.optStr("url") ?: throw IllegalArgumentException("anime.url")
    title = o.optStr("title") ?: ""
    thumbnail_url = o.optStr("thumbnailUrl")
    artist = o.optStr("artist")
    author = o.optStr("author")
    description = o.optStr("description")
    genre = o.optStr("genre")
    status = o["status"]?.jsonPrimitive?.intOrNull ?: 0
    update_strategy = o.optStr("updateStrategy")
        ?.let { runCatching { eu.kanade.tachiyomi.animesource.model.AnimeUpdateStrategy.valueOf(it) }.getOrNull() }
        ?: eu.kanade.tachiyomi.animesource.model.AnimeUpdateStrategy.ALWAYS_UPDATE
    fetch_type = o.optStr("fetchType")
        ?.let { runCatching { FetchType.valueOf(it) }.getOrNull() }
        ?: FetchType.Episodes
    season_number = o["seasonNumber"]?.jsonPrimitive?.doubleOrNull ?: -1.0
    initialized = o["initialized"]?.jsonPrimitive?.booleanOrNull ?: false
    (o["memo"] as? JsonObject)?.let { memo = it }
}

internal fun episodeFrom(o: JsonObject) = SEpisode.create().apply {
    url = o.optStr("url") ?: throw IllegalArgumentException("episode.url")
    name = o.optStr("name") ?: ""
    episode_number = o["chapterNumber"]?.jsonPrimitive?.floatOrNull ?: -1f
    scanlator = o.optStr("scanlator")
    date_upload = o["dateUpload"]?.jsonPrimitive?.long ?: 0
    fillermark = o["fillermark"]?.jsonPrimitive?.booleanOrNull ?: false
    summary = o.optStr("summary")
    preview_url = o.optStr("previewUrl")
    (o["memo"] as? JsonObject)?.let { memo = it }
}

private fun JsonObject.optStr(k: String) = (this[k] as? JsonPrimitive)?.takeIf { it !is JsonNull }?.contentOrNull

private val BASE_SOURCE_CLASSES = setOf<Class<*>>(
    AnimeSource::class.java,
    AnimeCatalogueSource::class.java,
    AnimeHttpSource::class.java,
    ParsedAnimeHttpSource::class.java,
    Any::class.java,
)

private fun overridesMethod(cls: Class<*>, name: String, vararg params: Class<*>): Boolean {
    var cur: Class<*>? = cls
    while (cur != null && cur !in BASE_SOURCE_CLASSES) {
        if (cur.declaredMethods.any { it.name == name && !it.isSynthetic && it.parameterTypes.contentEquals(params) }) {
            return true
        }
        cur = cur.superclass
    }
    return false
}

internal suspend fun fetchAnimeUpdate(
    src: AnimeSource,
    input: SAnime,
    existingEpisodes: List<SEpisode>,
    needsDetails: Boolean,
    needsEpisodes: Boolean,
): Pair<SAnime, List<SEpisode>> {
    val hasCombinedEp = overridesMethod(
        src.javaClass,
        "getAnimeEpisodeUpdate",
        SAnime::class.java,
        List::class.java,
        Boolean::class.javaPrimitiveType!!,
        Boolean::class.javaPrimitiveType!!,
        Continuation::class.java,
    )
    val hasCombinedSeason = overridesMethod(
        src.javaClass,
        "getAnimeSeasonUpdate",
        SAnime::class.java,
        List::class.java,
        Boolean::class.javaPrimitiveType!!,
        Boolean::class.javaPrimitiveType!!,
        Continuation::class.java,
    )

    if (input.fetch_type == FetchType.Seasons) {
        val (details, seasons) = if (hasCombinedSeason) {
            val u = src.getAnimeSeasonUpdate(input, emptyList(), needsDetails, needsEpisodes)
            u.anime to u.seasons
        } else {
            val d = if (needsDetails) src.getAnimeDetails(input) else input
            ensureIdentity(d, input)
            val s = if (needsEpisodes) src.getSeasonList(d) else emptyList()
            d to s
        }
        ensureIdentity(details, input)
        val episodes = if (needsEpisodes) flattenSeasons(src, seasons, 0) else emptyList()
        return details to episodes
    }

    if (hasCombinedEp) {
        val u = src.getAnimeEpisodeUpdate(input, existingEpisodes, needsDetails, needsEpisodes)
        ensureIdentity(u.anime, input)
        if (needsEpisodes && u.episodes.isEmpty() && u.anime.fetch_type == FetchType.Seasons) {
            val seasons = if (hasCombinedSeason) {
                src.getAnimeSeasonUpdate(u.anime, emptyList(), false, true).seasons
            } else {
                src.getSeasonList(u.anime)
            }
            return u.anime to flattenSeasons(src, seasons, 0)
        }
        return u.anime to u.episodes
    }

    val details = if (needsDetails) src.getAnimeDetails(input) else input
    ensureIdentity(details, input)
    if (!needsEpisodes) return details to emptyList()
    if (details.fetch_type == FetchType.Seasons) {
        val seasons = src.getSeasonList(details)
        return details to flattenSeasons(src, seasons, 0)
    }
    return details to src.getEpisodeList(details)
}

private fun ensureIdentity(target: SAnime, fallback: SAnime) {
    if (runCatching { target.url }.isFailure) target.url = fallback.url
    if (runCatching { target.title }.isFailure) target.title = fallback.title
}

private suspend fun flattenSeasons(src: AnimeSource, seasons: List<SAnime>, depth: Int): List<SEpisode> {
    if (seasons.isEmpty() || depth > 3) return emptyList()
    val multiple = seasons.size > 1
    val out = ArrayList<SEpisode>()
    for (season in seasons) {
        val title = runCatching { season.title }.getOrDefault("").trim()
        val eps = runCatching {
            if (season.fetch_type == FetchType.Seasons && depth < 3) {
                flattenSeasons(src, src.getSeasonList(season), depth + 1)
            } else {
                src.getEpisodeList(season)
            }
        }.getOrElse { emptyList() }
        for (ep in eps) {
            if (multiple && title.isNotEmpty()) {
                val epName = runCatching { ep.name }.getOrDefault("")
                if (!epName.startsWith(title, ignoreCase = true)) {
                    ep.name = if (epName.isNotEmpty()) "$title · $epName" else title
                }
            }
            out.add(ep)
        }
    }
    return out
}

internal suspend fun resolveEpisodeVideos(
    src: AnimeSource,
    episode: SEpisode,
    httpServers: ConcurrentHashMap<Long, HttpServer>,
): List<Video> {
    val usesHosters = overridesMethod(src.javaClass, "getHosterList", SEpisode::class.java, Continuation::class.java) ||
        overridesMethod(src.javaClass, "hosterListParse", Response::class.java)

    val rawVideos = if (usesHosters) {
        resolveFromHosters(src, episode)
    } else {
        src.getVideoList(episode).mapNotNull { resolveSingleVideo(src, it) }
    }

    val sorted = if (rawVideos.any { it.preferred }) {
        rawVideos.sortedByDescending { it.preferred }
    } else {
        rawVideos
    }

    return rewritePlaceholderUrls(src, sorted, httpServers)
}

private suspend fun resolveFromHosters(src: AnimeSource, episode: SEpisode): List<Video> {
    val fetched = src.getHosterList(episode)
    val hosters = if (src is AnimeHttpSource) with(src) { fetched.sortHosters() } else fetched
    val eager = hosters.filter { !it.lazy }
    val lazy = hosters.filter { it.lazy }

    val fromEager = if (eager.isNotEmpty()) {
        coroutineScope {
            eager.map { hoster ->
                async {
                    runCatching { videosForHoster(src, hoster) }
                        .onFailure { it.printStackTrace() }
                        .getOrElse { emptyList() }
                }
            }.awaitAll().flatten()
        }
    } else {
        emptyList()
    }
    if (fromEager.isNotEmpty()) return fromEager

    for (hoster in lazy) {
        val list = runCatching { videosForHoster(src, hoster) }
            .onFailure { it.printStackTrace() }
            .getOrElse { emptyList() }
        if (list.isNotEmpty()) return list
    }
    return emptyList()
}

private suspend fun videosForHoster(src: AnimeSource, hoster: Hoster): List<Video> {
    val list = hoster.videoList ?: src.getVideoList(hoster)
    val sorted = if (src is AnimeHttpSource) src.hostSortVideos(list) else list
    val label = hoster.hosterName.takeIf { it.isNotEmpty() && it != Hoster.NO_HOSTER_LIST }
    return sorted.mapNotNull { video ->
        val resolved = resolveSingleVideo(src, video) ?: return@mapNotNull null
        if (label != null) {
            val title = resolved.videoTitle.ifEmpty { resolved.quality }
            val prefixed = when {
                title.isEmpty() -> label
                title.contains(label, ignoreCase = true) -> title
                else -> "$label - $title"
            }
            resolved.copy(videoTitle = prefixed)
        } else {
            resolved
        }
    }
}

private suspend fun resolveSingleVideo(src: AnimeSource, video: Video): Video? {
    val hasUrl = video.videoUrl.isNotEmpty() && video.videoUrl != "null"
    if (src !is AnimeHttpSource) return video.takeIf { hasUrl }

    val overridesResolve = overridesMethod(src.javaClass, "resolveVideo", Video::class.java, Continuation::class.java)
    if (!video.initialized && overridesResolve) {
        val resolved = runCatching { src.resolveVideo(video) }.onFailure { it.printStackTrace() }.getOrNull()
        if (resolved != null && resolved.videoUrl.isNotEmpty() && resolved.videoUrl != "null") {
            return resolved
        }
    }
    if (hasUrl) return video

    val overridesLegacyUrl = overridesMethod(src.javaClass, "getVideoUrl", Video::class.java, Continuation::class.java) ||
        overridesMethod(src.javaClass, "fetchVideoUrl", Video::class.java) ||
        overridesMethod(src.javaClass, "videoUrlParse", Response::class.java)
    if (overridesLegacyUrl && video.url.isNotEmpty()) {
        @Suppress("DEPRECATION")
        val resolvedUrl = runCatching { src.getVideoUrl(video) }.onFailure { it.printStackTrace() }.getOrNull()
        if (!resolvedUrl.isNullOrEmpty() && resolvedUrl != "null") {
            return video.copy(videoUrl = resolvedUrl, initialized = true)
        }
    }
    return null
}

private fun rewritePlaceholderUrls(
    src: AnimeSource,
    videos: List<Video>,
    httpServers: ConcurrentHashMap<Long, HttpServer>,
): List<Video> {
    if (src !is AnimeHttpSource) return videos
    val placeholder = HttpServer.PLACEHOLDER_URL
    val needsServer = videos.any { v ->
        v.videoUrl.startsWith(placeholder) ||
            v.subtitleTracks.any { it.url.startsWith(placeholder) } ||
            v.audioTracks.any { it.url.startsWith(placeholder) }
    }
    if (!needsServer) return videos

    val server = httpServers.computeIfAbsent(src.id) {
        val created = src.createHttpServer() ?: throw IllegalStateException("${src.name} returned placeholder URL without HttpServer")
        if (!created.isAlive) created.start()
        created
    }
    val base = server.url
    fun rewrite(u: String) = if (u.startsWith(placeholder)) base + u.removePrefix(placeholder) else u
    return videos.map { v ->
        v.copy(
            videoUrl = rewrite(v.videoUrl),
            subtitleTracks = v.subtitleTracks.map { Track(rewrite(it.url), it.lang) },
            audioTracks = v.audioTracks.map { Track(rewrite(it.url), it.lang) },
        )
    }
}

internal fun AnimeFilterList.toJson(): JsonArray = JsonArray(map { it.filterJson() })

private fun AnimeFilter<*>.filterJson(): JsonObject = buildJsonObject {
    put("name", name)
    when (val f = this@filterJson) {
        is AnimeFilter.Header -> put("type", "header")
        is AnimeFilter.Separator -> put("type", "separator")
        is AnimeFilter.Select<*> -> {
            put("type", "select")
            put("values", JsonArray(f.values.map { JsonPrimitive(it.toString()) }))
            put("state", f.state)
        }
        is AnimeFilter.Text -> {
            put("type", "text")
            put("state", f.state)
        }
        is AnimeFilter.CheckBox -> {
            put("type", "checkbox")
            put("state", f.state)
        }
        is AnimeFilter.TriState -> {
            put("type", "tristate")
            put("state", f.state)
        }
        is AnimeFilter.Group<*> -> {
            put("type", "group")
            put("filters", JsonArray(f.state.mapNotNull { (it as? AnimeFilter<*>)?.filterJson() }))
        }
        is AnimeFilter.Sort -> {
            put("type", "sort")
            put("values", JsonArray(f.values.map { JsonPrimitive(it) }))
            put("state", f.state?.let { s -> buildJsonObject { put("index", s.index); put("ascending", s.ascending) } } ?: JsonNull)
        }
    }
}

internal fun AnimeFilterList.applyJson(states: JsonArray) {
    zip(states).forEach { (f, s) -> (s as? JsonObject)?.let { f.applyState(it) } }
}

private fun AnimeFilter<*>.applyState(s: JsonObject) {
    val st = s["state"]
    when (val f = this) {
        is AnimeFilter.Select<*> -> st?.jsonPrimitive?.intOrNull?.let { f.state = it.coerceIn(0, maxOf(0, f.values.size - 1)) }
        is AnimeFilter.Text -> st?.jsonPrimitive?.contentOrNull?.let { f.state = it }
        is AnimeFilter.CheckBox -> st?.jsonPrimitive?.booleanOrNull?.let { f.state = it }
        is AnimeFilter.TriState -> st?.jsonPrimitive?.intOrNull?.let { f.state = it.coerceIn(0, 2) }
        is AnimeFilter.Group<*> -> s["filters"]?.jsonArray?.let { arr ->
            f.state.zip(arr).forEach { (c, cs) -> (c as? AnimeFilter<*>)?.applyState(cs.jsonObject) }
        }
        is AnimeFilter.Sort -> f.state = (st as? JsonObject)?.let {
            val index = it["index"]?.jsonPrimitive?.intOrNull ?: return
            AnimeFilter.Sort.Selection(index.coerceIn(0, maxOf(0, f.values.size - 1)), it["ascending"]?.jsonPrimitive?.booleanOrNull ?: true)
        }
        else -> {}
    }
}
