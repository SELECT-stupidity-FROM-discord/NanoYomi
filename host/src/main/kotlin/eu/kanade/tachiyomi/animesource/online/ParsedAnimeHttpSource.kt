package eu.kanade.tachiyomi.animesource.online

import eu.kanade.tachiyomi.animesource.model.AnimesPage
import eu.kanade.tachiyomi.animesource.model.SAnime
import eu.kanade.tachiyomi.animesource.model.SEpisode
import eu.kanade.tachiyomi.animesource.model.Video
import eu.kanade.tachiyomi.util.asJsoup
import okhttp3.Response
import org.jsoup.nodes.Document
import org.jsoup.nodes.Element

@Suppress("unused", "unused_parameter")
abstract class ParsedAnimeHttpSource : AnimeHttpSource() {

    override fun popularAnimeParse(response: Response): AnimesPage {
        val document = response.asJsoup()
        val animes = document.select(popularAnimeSelector()).map { popularAnimeFromElement(it) }
        val nextPage = popularAnimeNextPageSelector()?.let { document.select(it).firstOrNull() }
        return AnimesPage(animes, nextPage != null)
    }

    protected open fun popularAnimeSelector(): String = throw UnsupportedOperationException()
    protected open fun popularAnimeFromElement(element: Element): SAnime = throw UnsupportedOperationException()
    protected open fun popularAnimeNextPageSelector(): String? = null

    override fun searchAnimeParse(response: Response): AnimesPage {
        val document = response.asJsoup()
        val animes = document.select(searchAnimeSelector()).map { searchAnimeFromElement(it) }
        val nextPage = searchAnimeNextPageSelector()?.let { document.select(it).firstOrNull() }
        return AnimesPage(animes, nextPage != null)
    }

    protected open fun searchAnimeSelector(): String = throw UnsupportedOperationException()
    protected open fun searchAnimeFromElement(element: Element): SAnime = throw UnsupportedOperationException()
    protected open fun searchAnimeNextPageSelector(): String? = null

    override fun latestUpdatesParse(response: Response): AnimesPage {
        val document = response.asJsoup()
        val animes = document.select(latestUpdatesSelector()).map { latestUpdatesFromElement(it) }
        val nextPage = latestUpdatesNextPageSelector()?.let { document.select(it).firstOrNull() }
        return AnimesPage(animes, nextPage != null)
    }

    protected open fun latestUpdatesSelector(): String = throw UnsupportedOperationException()
    protected open fun latestUpdatesFromElement(element: Element): SAnime = throw UnsupportedOperationException()
    protected open fun latestUpdatesNextPageSelector(): String? = null

    override fun animeDetailsParse(response: Response): SAnime = animeDetailsParse(response.asJsoup())
    protected open fun animeDetailsParse(document: Document): SAnime = throw UnsupportedOperationException()

    override fun episodeListParse(response: Response): List<SEpisode> =
        response.asJsoup().select(episodeListSelector()).map { episodeFromElement(it) }

    protected open fun episodeListSelector(): String = throw UnsupportedOperationException()
    protected open fun episodeFromElement(element: Element): SEpisode = throw UnsupportedOperationException()

    override fun seasonListParse(response: Response): List<SAnime> =
        response.asJsoup().select(seasonListSelector()).map { seasonFromElement(it) }

    protected open fun seasonListSelector(): String = throw UnsupportedOperationException()
    protected open fun seasonFromElement(element: Element): SAnime = throw UnsupportedOperationException()

    override fun videoListParse(response: Response): List<Video> =
        response.asJsoup().select(videoListSelector()).map { videoFromElement(it) }

    protected open fun videoListSelector(): String = throw UnsupportedOperationException()
    protected open fun videoFromElement(element: Element): Video = throw UnsupportedOperationException()

    override fun videoUrlParse(response: Response): String = videoUrlParse(response.asJsoup())
    protected open fun videoUrlParse(document: Document): String = throw UnsupportedOperationException()
}
