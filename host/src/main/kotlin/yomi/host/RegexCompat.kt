package yomi.host

import java.util.regex.Pattern

object RegexCompat {
    private val DOT_NEWLINE = Regex("""\(\?:(?:\.\\?\|\\n|\\n\|\.|\.\|\\r\|\\n|\.\|\\r\\n|\\r\\n\|\.)\)""")
    private val ESCAPED_ALT = Regex("""(\((?:\?:)?)(?:(\[\^[^\]]*\\\\[^\]]*\])\|(\\\\\.|\\\\\[\\s\\S\])|(\\\\\.|\\\\\[\\s\\S\])\|(\[\^[^\]]*\\\\[^\]]*\]))\)([*+])(?!\?|\+)""")

    @JvmStatic
    fun compile(regex: String): Pattern = Pattern.compile(rewrite(regex))

    @JvmStatic
    fun compile(regex: String, flags: Int): Pattern = Pattern.compile(rewrite(regex), flags)

    @JvmStatic
    fun rewrite(pattern: String): String {
        if (!pattern.contains("|")) return pattern
        var out = DOT_NEWLINE.replace(pattern) { """[\s\S]""" }
        out = ESCAPED_ALT.replace(out) { m ->
            val open = m.groups[1]!!.value
            val charClass = m.groups[2]?.value ?: m.groups[5]!!.value
            val escapeBranch = m.groups[3]?.value ?: m.groups[4]!!.value
            val quant = m.groups[6]!!.value
            if (isSafePossessive(out, m.range.last + 1, charClass)) {
                "$open$charClass++|$escapeBranch)$quant+"
            } else if (open == "(?:") {
                if (quant == "*") {
                    "$charClass*(?:$escapeBranch$charClass*)*"
                } else {
                    "(?:$charClass|$escapeBranch)$charClass*(?:$escapeBranch$charClass*)*"
                }
            } else {
                m.value
            }
        }
        return out
    }

    private fun isSafePossessive(pattern: String, after: Int, charClass: String): Boolean {
        var i = after
        while (i < pattern.length && pattern[i] == ')') i++
        if (i >= pattern.length) return true
        val next = pattern[i]
        if (next == '$') return true
        val target = if (next == '\\' && i + 1 < pattern.length) pattern[i + 1] else next
        val inner = charClass.substring(2, charClass.length - 1)
        var j = 0
        while (j < inner.length) {
            val c = if (inner[j] == '\\' && j + 1 < inner.length) {
                j++
                inner[j]
            } else {
                inner[j]
            }
            if (c == target) return true
            j++
        }
        return false
    }
}
