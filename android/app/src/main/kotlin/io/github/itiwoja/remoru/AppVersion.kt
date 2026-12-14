package io.github.itiwoja.remoru

/**
 * リリースの版（タグ `v0.2.0`・`v0.3.0-rc.1`、または versionName `0.2.0`）。
 * 正式版は同じ番号の rc より新しい。開発のビルド（`0.0.0-dev`）など、この形でないものは null。
 * versionCode も同じ規則で作る（app/build.gradle.kts の versionCodeOf と合わせる）
 */
data class AppVersion(val major: Int, val minor: Int, val patch: Int, val rc: Int?) : Comparable<AppVersion> {

    override fun compareTo(other: AppVersion): Int =
        compareValuesBy(this, other, { it.major }, { it.minor }, { it.patch }, { it.rc ?: Int.MAX_VALUE })

    override fun toString(): String = "$major.$minor.$patch" + (rc?.let { "-rc.$it" } ?: "")

    companion object {
        private val PATTERN = Regex("""v?(\d{1,3})\.(\d{1,2})\.(\d{1,2})(?:-rc\.(\d{1,2}))?""")

        fun parse(s: String?): AppVersion? {
            val m = PATTERN.matchEntire(s?.trim() ?: return null) ?: return null
            val (major, minor, patch, rc) = m.destructured
            return AppVersion(major.toInt(), minor.toInt(), patch.toInt(), rc.takeIf { it.isNotEmpty() }?.toInt())
        }
    }
}

/** 入っている版より新しいリリースか。入っているのが開発のビルドなら更新しない（鍵が違い入れられない） */
fun isNewerRelease(installed: String?, releaseTag: String?): Boolean {
    val cur = AppVersion.parse(installed) ?: return false
    val next = AppVersion.parse(releaseTag) ?: return false
    return next > cur
}
