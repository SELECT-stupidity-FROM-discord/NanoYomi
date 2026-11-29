package yomi.host

import eu.kanade.tachiyomi.AppInfo
import eu.kanade.tachiyomi.animesource.model.AnimesPage
import eu.kanade.tachiyomi.animesource.model.FetchType
import eu.kanade.tachiyomi.animesource.model.Hoster
import eu.kanade.tachiyomi.animesource.model.HttpServer
import eu.kanade.tachiyomi.animesource.model.SAnime
import eu.kanade.tachiyomi.animesource.model.SAnimeEpisodeUpdate
import eu.kanade.tachiyomi.animesource.model.SEpisode
import eu.kanade.tachiyomi.animesource.model.Video
import eu.kanade.tachiyomi.animesource.online.AnimeHttpSource
import eu.kanade.tachiyomi.network.JavaScriptEngine
import fi.iki.elonen.NanoHTTPD
import kotlinx.coroutines.runBlocking
import okhttp3.Headers
import okhttp3.Request
import okhttp3.Response
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.Assertions.assertTrue
import org.junit.jupiter.api.Test
import java.util.concurrent.ConcurrentHashMap

class AnimeSupportTest {

    @Test
    fun parsesPlainTextAnimeAndMangaManifests() {
        val animeXml = """
            <manifest package="eu.kanade.tachiyomi.animeextension.en.demo">
                <application>
                    <meta-data android:name="tachiyomi.animeextension.class" android:value=".Demo;.DemoTwo"/>
                </application>
            </manifest>
        """.trimIndent()
        val m = ApkLoader.parseManifest(animeXml.toByteArray())
        assertEquals("eu.kanade.tachiyomi.animeextension.en.demo", m.pkg)
        assertEquals(
            listOf(
                "eu.kanade.tachiyomi.animeextension.en.demo.Demo",
                "eu.kanade.tachiyomi.animeextension.en.demo.DemoTwo",
            ),
            m.classes,
        )
    }

    @Test
    fun videoAndHosterSupportLib14Lib16AndLib17Constructors() {
        val v14 = Video("https://page", "1080p", "https://cdn/v.mp4", Headers.headersOf("Referer", "https://page"))
        assertEquals("https://cdn/v.mp4", v14.videoUrl)
        assertEquals("1080p", v14.videoTitle)
        assertEquals("1080p", v14.quality)
        assertEquals("https://page", v14.url)

        val v16 = Video(videoUrl = "https://cdn/16.m3u8", videoTitle = "720p", resolution = 720, preferred = true, initialized = true)
        assertEquals("https://cdn/16.m3u8", v16.videoUrl)
        assertEquals("720p", v16.videoTitle)
        assertTrue(v16.preferred)

        val h16 = Hoster("https://hoster", "Server A", null, "data", false)
        assertEquals("Server A", h16.hosterName)
        assertEquals("data", h16.internalData)

        assertTrue(AppInfo.getVersionCode() > 0)
        assertTrue(AppInfo.getVersionName().isNotEmpty())
    }

    @Test
    fun hostResolvesHosterVideosAndFallsBackToLazyHosters() = runBlocking {
        val src = object : AnimeHttpSource() {
            override val name = "HosterDemo"
            override val baseUrl = "https://example.test"
            override val lang = "en"
            override val supportsLatest = false

            override suspend fun getHosterList(episode: SEpisode): List<Hoster> = listOf(
                Hoster("https://broken", "Broken", lazy = false),
                Hoster("https://lazy", "LazyServer", lazy = true),
            )

            override suspend fun getVideoList(hoster: Hoster): List<Video> = when (hoster.hosterName) {
                "Broken" -> throw RuntimeException("mirror down")
                else -> listOf(
                    Video(videoUrl = "", videoTitle = "1080p", internalData = "tok123", initialized = false),
                )
            }

            override suspend fun resolveVideo(video: Video): Video =
                video.copy(videoUrl = "https://cdn.example.test/${video.internalData}.m3u8", initialized = true)
        }

        val ep = SEpisode.create().apply { url = "/ep/1"; name = "Ep 1" }
        val videos = resolveEpisodeVideos(src, ep, ConcurrentHashMap())
        assertEquals(1, videos.size)
        assertEquals("https://cdn.example.test/tok123.m3u8", videos[0].videoUrl)
        assertEquals("LazyServer - 1080p", videos[0].videoTitle)
    }

    @Test
    fun hostFlattensSeasonsAndSupportsV17CombinedUpdate() = runBlocking {
        val seasonSrc = object : AnimeHttpSource() {
            override val name = "SeasonDemo"
            override val baseUrl = "https://example.test"
            override val lang = "en"
            override val supportsLatest = false

            override suspend fun getAnimeDetails(anime: SAnime): SAnime = anime.apply { initialized = true }

            override suspend fun getSeasonList(anime: SAnime): List<SAnime> = listOf(
                SAnime.create().apply { url = "/s1"; title = "Season 1"; fetch_type = FetchType.Episodes },
                SAnime.create().apply { url = "/s2"; title = "Season 2"; fetch_type = FetchType.Episodes },
            )

            override suspend fun getEpisodeList(anime: SAnime): List<SEpisode> = listOf(
                SEpisode.create().apply { url = "${anime.url}/ep1"; name = "Episode 1"; episode_number = 1f },
            )
        }

        val anime = SAnime.create().apply { url = "/show"; title = "Show"; fetch_type = FetchType.Seasons }
        val (_, eps) = fetchAnimeUpdate(seasonSrc, anime, emptyList(), true, true)
        assertEquals(2, eps.size)
        assertEquals("Season 1 · Episode 1", eps[0].name)
        assertEquals("Season 2 · Episode 1", eps[1].name)

        val v17Src = object : AnimeHttpSource() {
            override val name = "V17Demo"
            override val baseUrl = "https://example.test"
            override val lang = "en"
            override val supportsLatest = false

            override suspend fun getAnimeEpisodeUpdate(
                anime: SAnime,
                episodes: List<SEpisode>,
                fetchDetails: Boolean,
                fetchEpisodes: Boolean,
            ): SAnimeEpisodeUpdate = SAnimeEpisodeUpdate(
                anime.apply { description = "from v17" },
                listOf(SEpisode.create().apply { url = "/v17/1"; name = "Ep 1" }),
            )
        }

        val input17 = SAnime.create().apply { url = "/v17"; title = "V17" }
        val (d17, e17) = fetchAnimeUpdate(v17Src, input17, emptyList(), true, true)
        assertEquals("from v17", d17.description)
        assertEquals(1, e17.size)
    }

    @Test
    fun hostStartsHttpServerForV17PlaceholderUrls() = runBlocking {
        val servers = ConcurrentHashMap<Long, HttpServer>()
        try {
            val src = object : AnimeHttpSource() {
                override val name = "ServerDemo"
                override val baseUrl = "https://example.test"
                override val lang = "en"
                override val supportsLatest = false

                override fun createHttpServer(): HttpServer = object : HttpServer() {
                    override fun serve(session: IHTTPSession): NanoHTTPD.Response =
                        newFixedLengthResponse("ok")
                }

                override suspend fun getVideoList(episode: SEpisode): List<Video> = listOf(
                    Video(videoUrl = "${HttpServer.PLACEHOLDER_URL}/stream.m3u8", videoTitle = "Local", initialized = true),
                )
            }
            val ep = SEpisode.create().apply { url = "/ep"; name = "Ep" }
            val vids = resolveEpisodeVideos(src, ep, servers)
            assertEquals(1, vids.size)
            assertTrue(vids[0].videoUrl.startsWith("http://127.0.0.1:"))
            assertTrue(vids[0].videoUrl.endsWith("/stream.m3u8"))
        } finally {
            servers.values.forEach { it.stop() }
        }
    }

    @Test
    fun javascriptEngineAndQuickJsSupportBase64() = runBlocking {
        val js = JavaScriptEngine(android.app.Application())
        val out: String = js.evaluate("atob(btoa('hello aniyomi'))")
        assertEquals("hello aniyomi", out)
    }

    @Test
    fun regexCompatPreventsStackOverflowOnLargeEscapedStrings() {
        val payload = buildString {
            append("JSON.parse('")
            repeat(30_000) { append("hello \\\"world\\\" ") }
            append("')")
        }
        val pat = RegexCompat.compile("""JSON\.parse\('((?:[^'\\]|\\.)*)'\)""")
        val m = pat.matcher(payload)
        assertTrue(m.find())
        assertEquals(480_000, m.group(1).length)
    }
}
