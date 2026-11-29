package eu.kanade.tachiyomi.torrentutils

import eu.kanade.tachiyomi.network.GET
import eu.kanade.tachiyomi.network.NetworkHelper
import eu.kanade.tachiyomi.network.awaitSuccess
import eu.kanade.tachiyomi.torrentutils.model.TorrentFile
import eu.kanade.tachiyomi.torrentutils.model.TorrentInfo
import uy.kohesive.injekt.Injekt
import uy.kohesive.injekt.api.get
import java.net.URLDecoder
import java.security.MessageDigest

@Suppress("unused")
object TorrentUtils {
    suspend fun getTorrentInfo(url: String, title: String): TorrentInfo {
        if (url.startsWith("magnet:", ignoreCase = true)) {
            return parseMagnet(url, title)
        }
        val bytes = Injekt.get<NetworkHelper>().client.newCall(GET(url)).awaitSuccess().use { it.body.bytes() }
        return parseTorrentBytes(bytes, title)
    }

    private fun parseMagnet(uri: String, fallbackTitle: String): TorrentInfo {
        val query = uri.substringAfter("?", "")
        var hash = ""
        var dn = fallbackTitle
        val trackers = mutableListOf<String>()
        for (part in query.split("&")) {
            val eq = part.indexOf('=')
            if (eq <= 0) continue
            val k = part.substring(0, eq)
            val v = URLDecoder.decode(part.substring(eq + 1), "UTF-8")
            when (k) {
                "xt" -> if (v.startsWith("urn:btih:", ignoreCase = true)) {
                    hash = normalizeInfoHash(v.substring(9))
                }
                "dn" -> if (v.isNotBlank()) dn = v
                "tr" -> if (v.isNotBlank()) trackers.add(v)
            }
        }
        val name = dn.ifBlank { hash }
        val file = TorrentFile(name, 0, 0L, hash, trackers)
        return TorrentInfo(name, listOf(file), hash, 0L, trackers)
    }

    private fun normalizeInfoHash(raw: String): String {
        val s = raw.trim()
        if (s.length == 40) return s.lowercase()
        if (s.length == 32) {
            val alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
            val out = ByteArray(20)
            var buffer = 0
            var bits = 0
            var idx = 0
            for (ch in s.uppercase()) {
                val v = alphabet.indexOf(ch)
                if (v < 0) continue
                buffer = (buffer shl 5) or v
                bits += 5
                if (bits >= 8 && idx < 20) {
                    bits -= 8
                    out[idx++] = ((buffer shr bits) and 0xFF).toByte()
                }
            }
            return out.joinToString("") { "%02x".format(it) }
        }
        return s.lowercase()
    }

    private fun parseTorrentBytes(bytes: ByteArray, fallbackTitle: String): TorrentInfo {
        val parser = BencodeParser(bytes)
        val root = parser.parse() as? Map<*, *> ?: throw IllegalArgumentException("invalid torrent file")
        val infoSlice = parser.infoSlice ?: throw IllegalArgumentException("torrent missing info dict")
        val hash = MessageDigest.getInstance("SHA-1").digest(infoSlice).joinToString("") { "%02x".format(it) }

        val trackers = LinkedHashSet<String>()
        (root["announce"] as? ByteArray)?.toString(Charsets.UTF_8)?.takeIf { it.isNotBlank() }?.let { trackers.add(it) }
        (root["announce-list"] as? List<*>)?.forEach { tier ->
            (tier as? List<*>)?.forEach { entry ->
                (entry as? ByteArray)?.toString(Charsets.UTF_8)?.takeIf { it.isNotBlank() }?.let { trackers.add(it) }
            }
        }
        val trackerList = trackers.toList()

        val info = root["info"] as? Map<*, *> ?: throw IllegalArgumentException("torrent missing info dict")
        val torrentName = (info["name.utf-8"] as? ByteArray ?: info["name"] as? ByteArray)
            ?.toString(Charsets.UTF_8)
            ?.takeIf { it.isNotBlank() }
            ?: fallbackTitle

        val rawFiles = info["files"] as? List<*>
        val files = if (rawFiles != null) {
            rawFiles.mapIndexedNotNull { idx, entry ->
                val f = entry as? Map<*, *> ?: return@mapIndexedNotNull null
                val len = (f["length"] as? Long) ?: 0L
                val pathList = (f["path.utf-8"] as? List<*> ?: f["path"] as? List<*>)
                    ?.mapNotNull { (it as? ByteArray)?.toString(Charsets.UTF_8) }
                    .orEmpty()
                val rel = pathList.joinToString("/").ifEmpty { "$torrentName/$idx" }
                TorrentFile(rel, idx, len, hash, trackerList)
            }
        } else {
            val len = (info["length"] as? Long) ?: 0L
            listOf(TorrentFile(torrentName, 0, len, hash, trackerList))
        }
        val totalSize = files.sumOf { it.size }
        return TorrentInfo(torrentName, files, hash, totalSize, trackerList)
    }

    private class BencodeParser(private val data: ByteArray) {
        private var pos = 0
        var infoSlice: ByteArray? = null

        fun parse(): Any = when (val b = data[pos].toInt().toChar()) {
            'i' -> parseInt()
            'l' -> parseList()
            'd' -> parseDict()
            in '0'..'9' -> parseBytes()
            else -> throw IllegalArgumentException("unexpected bencode byte '$b' at $pos")
        }

        private fun parseInt(): Long {
            pos++
            val start = pos
            while (data[pos] != 'e'.code.toByte()) pos++
            val value = String(data, start, pos - start, Charsets.US_ASCII).toLong()
            pos++
            return value
        }

        private fun parseBytes(): ByteArray {
            val start = pos
            while (data[pos] != ':'.code.toByte()) pos++
            val len = String(data, start, pos - start, Charsets.US_ASCII).toInt()
            pos++
            val out = data.copyOfRange(pos, pos + len)
            pos += len
            return out
        }

        private fun parseList(): List<Any> {
            pos++
            val list = ArrayList<Any>()
            while (data[pos] != 'e'.code.toByte()) list.add(parse())
            pos++
            return list
        }

        private fun parseDict(): Map<String, Any> {
            pos++
            val map = LinkedHashMap<String, Any>()
            while (data[pos] != 'e'.code.toByte()) {
                val key = parseBytes().toString(Charsets.UTF_8)
                val valStart = pos
                val value = parse()
                if (key == "info" && infoSlice == null) {
                    infoSlice = data.copyOfRange(valStart, pos)
                }
                map[key] = value
            }
            pos++
            return map
        }
    }
}
