package io.github.itiwoja.remoru

/**
 * Web が動く WebView（Chromium）のいちばん古い版。Web は Vite の既定の build.target
 * （baseline-widely-available：chrome111）で書き出すので、それに合わせる。
 * Vite を上げて既定の target が変わったら、ここも直す（docs/design/03_architecture.md「Android アプリ（APK）」）
 */
const val MIN_WEBVIEW_MAJOR = 111

/** WebView の versionName（例 "83.0.4103.106"）が Web を動かせる版か。版が分からないときは開いてみる */
fun isWebViewSupported(versionName: String?): Boolean {
    val major = versionName?.substringBefore('.')?.toIntOrNull() ?: return true
    return major >= MIN_WEBVIEW_MAJOR
}
