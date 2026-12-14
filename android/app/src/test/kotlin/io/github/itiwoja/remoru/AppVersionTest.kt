package io.github.itiwoja.remoru

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class AppVersionTest {

    @Test
    fun parsesTagsAndVersionNames() {
        assertEquals(AppVersion(0, 2, 0, null), AppVersion.parse("v0.2.0"))
        assertEquals(AppVersion(0, 2, 0, null), AppVersion.parse("0.2.0"))
        assertEquals(AppVersion(1, 10, 3, 2), AppVersion.parse("v1.10.3-rc.2"))
    }

    @Test
    fun rejectsOtherForms() {
        assertNull(AppVersion.parse(null))
        assertNull(AppVersion.parse("0.0.0-dev"))
        assertNull(AppVersion.parse("abc1234"))
        assertNull(AppVersion.parse("v1.2"))
    }

    @Test
    fun releaseIsNewerThanItsRc() {
        assertTrue(AppVersion.parse("0.3.0")!! > AppVersion.parse("0.3.0-rc.9")!!)
        assertTrue(AppVersion.parse("0.3.0-rc.2")!! > AppVersion.parse("0.3.0-rc.1")!!)
        assertTrue(AppVersion.parse("0.3.0-rc.1")!! > AppVersion.parse("0.2.9")!!)
        assertTrue(AppVersion.parse("0.10.0")!! > AppVersion.parse("0.9.0")!!)
    }

    @Test
    fun newerRelease() {
        assertTrue(isNewerRelease("0.2.0", "v0.3.0"))
        assertFalse(isNewerRelease("0.3.0", "v0.3.0"))
        assertFalse(isNewerRelease("0.3.0", "v0.2.0"))
        // 開発のビルドは更新しない
        assertFalse(isNewerRelease("0.0.0-dev", "v0.3.0"))
        assertFalse(isNewerRelease("0.2.0", "nightly"))
    }
}
