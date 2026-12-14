package io.github.itiwoja.remoru

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.os.Build
import android.widget.Toast
import org.json.JSONObject
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest

/**
 * APK 自体の更新。GitHub の最新のリリースに新しい APK があれば、落として PackageInstaller で入れる。
 * 設計：docs/design/03_architecture.md「Android アプリ（APK）」の「APK の更新」
 */
object Updater {

    private const val LATEST_URL = "https://api.github.com/repos/itiwoja/remoru/releases/latest"
    private const val TIMEOUT_MS = 15_000

    /** 最新のリリースの APK */
    data class Release(val tag: String, val url: String, val size: Long, val sha256: String?)

    /** 入っている版より新しいリリースがあれば返す。無い・取れないときは null（ネットワークを使うので UI のスレッドで呼ばない） */
    fun findUpdate(installedVersion: String?): Release? {
        if (AppVersion.parse(installedVersion) == null) return null
        val json = try {
            get(LATEST_URL, "application/vnd.github+json").use { it.readBytes().toString(Charsets.UTF_8) }
        } catch (_: IOException) {
            return null
        }
        val release = try {
            parseRelease(JSONObject(json))
        } catch (_: org.json.JSONException) {
            null
        } ?: return null
        return release.takeIf { isNewerRelease(installedVersion, it.tag) }
    }

    private fun parseRelease(o: JSONObject): Release? {
        if (o.optBoolean("draft") || o.optBoolean("prerelease")) return null
        val tag = o.optString("tag_name")
        val assets = o.optJSONArray("assets") ?: return null
        for (i in 0 until assets.length()) {
            val a = assets.getJSONObject(i)
            if (!a.optString("name").endsWith(".apk")) continue
            val url = a.optString("browser_download_url")
            if (!url.startsWith("https://github.com/")) continue
            // GitHub は digest（"sha256:…"）を付ける。あれば落としたものと照らす
            val digest = a.optString("digest").takeIf { it.startsWith("sha256:") }?.removePrefix("sha256:")
            return Release(tag, url, a.optLong("size", -1), digest)
        }
        return null
    }

    /**
     * APK を落としてインストールのセッションに書き、確定する。結果は InstallReceiver に届く。
     * 署名が入っているものと違えば Android が断るので、ほかの人の APK は入らない（ネットワークを使うので UI のスレッドで呼ばない）
     */
    fun install(context: Context, release: Release) {
        val installer = context.packageManager.packageInstaller
        val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL).apply {
            setAppPackageName(context.packageName)
            if (release.size > 0) setSize(release.size)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                // 自分自身の更新なら確認を省ける（省けない端末では「更新」を押してもらう）
                setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
            }
        }
        val sessionId = installer.createSession(params)
        try {
            installer.openSession(sessionId).use { session ->
                val sha = MessageDigest.getInstance("SHA-256")
                get(release.url, "application/octet-stream").use { input ->
                    session.openWrite("remoru.apk", 0, release.size).use { out ->
                        val buf = ByteArray(64 * 1024)
                        while (true) {
                            val n = input.read(buf)
                            if (n < 0) break
                            sha.update(buf, 0, n)
                            out.write(buf, 0, n)
                        }
                        session.fsync(out)
                    }
                }
                val got = sha.digest().joinToString("") { "%02x".format(it) }
                if (release.sha256 != null && !got.equals(release.sha256, ignoreCase = true)) {
                    throw IOException("SHA-256 mismatch")
                }
                val intent = Intent(context, InstallReceiver::class.java)
                // PackageInstaller が結果を extras に入れるので MUTABLE にする（明示の Intent）
                val pending = PendingIntent.getBroadcast(
                    context,
                    sessionId,
                    intent,
                    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE,
                )
                session.commit(pending.intentSender)
            }
        } catch (e: Exception) {
            installer.abandonSession(sessionId)
            throw e
        }
    }

    private fun get(url: String, accept: String): java.io.InputStream {
        val conn = URL(url).openConnection() as HttpURLConnection
        conn.connectTimeout = TIMEOUT_MS
        conn.readTimeout = TIMEOUT_MS
        conn.instanceFollowRedirects = true
        conn.setRequestProperty("Accept", accept)
        conn.setRequestProperty("User-Agent", "remoru-android")
        if (conn.responseCode != HttpURLConnection.HTTP_OK) {
            conn.disconnect()
            throw IOException("HTTP ${conn.responseCode}")
        }
        return conn.inputStream
    }
}

/** インストールのセッションの結果。確認が要れば確認の画面を出し、失敗したら知らせる */
class InstallReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val confirm = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java)
                } else {
                    @Suppress("DEPRECATION")
                    intent.getParcelableExtra(Intent.EXTRA_INTENT)
                } ?: return
                context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            }
            PackageInstaller.STATUS_SUCCESS -> Unit
            PackageInstaller.STATUS_FAILURE_ABORTED -> Unit // 確認の画面で取り消した
            else -> {
                val detail = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE) ?: "status $status"
                Toast.makeText(context, context.getString(R.string.android_updateFailed) + "\n" + detail, Toast.LENGTH_LONG).show()
            }
        }
    }
}
