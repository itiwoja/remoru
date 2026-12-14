package io.github.itiwoja.remoru

import java.net.URI
import java.net.URISyntaxException

/**
 * 接続先の URL。[base] は保存する URL（`#` 以降を除く）、[full] は最初の読み込みに使う URL
 * （トークン付きリンク `…/#t=<token>` の `#` 以降を残す）。
 */
data class HostUrl(val base: String, val full: String)

/**
 * 入力を接続先の URL にする。スキームを省いたら https を付ける。https 以外・ホストの無いもの・
 * ユーザー情報の付いたものは null。
 */
fun parseHostUrl(input: String): HostUrl? {
    var s = input.trim()
    if (s.isEmpty() || s.any { it.isWhitespace() }) return null
    if (!s.contains("://")) s = "https://$s"
    val uri = try {
        URI(s)
    } catch (_: URISyntaxException) {
        return null
    }
    if (!uri.scheme.equals("https", ignoreCase = true)) return null
    val host = uri.host
    if (host.isNullOrEmpty() || uri.rawUserInfo != null) return null
    val path = uri.rawPath.takeUnless { it.isNullOrEmpty() } ?: "/"
    val port = if (uri.port == -1 || uri.port == 443) "" else ":${uri.port}"
    val query = uri.rawQuery?.let { "?$it" } ?: ""
    val base = "https://${host.lowercase()}$port$path$query"
    val full = uri.rawFragment?.let { "$base#$it" } ?: base
    return HostUrl(base, full)
}

/** [url] が [base] と同じオリジン（スキーム・ホスト・ポート）か */
fun isSameOrigin(base: String, url: String): Boolean {
    val a = parseOrNull(base) ?: return false
    val b = parseOrNull(url) ?: return false
    val scheme = a.scheme?.lowercase() ?: return false
    return scheme == b.scheme?.lowercase() &&
        a.host != null && a.host.equals(b.host, ignoreCase = true) &&
        effectivePort(a) == effectivePort(b)
}

private fun parseOrNull(s: String): URI? = try {
    URI(s)
} catch (_: URISyntaxException) {
    null
}

private fun effectivePort(u: URI): Int = when {
    u.port != -1 -> u.port
    u.scheme.equals("https", ignoreCase = true) -> 443
    u.scheme.equals("http", ignoreCase = true) -> 80
    else -> -1
}
