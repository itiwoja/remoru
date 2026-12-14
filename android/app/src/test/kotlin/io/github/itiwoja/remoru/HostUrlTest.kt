package io.github.itiwoja.remoru

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class HostUrlTest {
    @Test
    fun addsHttpsAndSlash() {
        assertEquals(HostUrl("https://dev.tail.ts.net/", "https://dev.tail.ts.net/"), parseHostUrl("  dev.tail.ts.net "))
    }

    @Test
    fun keepsPortAndLowercasesHost() {
        assertEquals("https://dev.tail.ts.net:8443/", parseHostUrl("https://DEV.Tail.ts.net:8443")?.base)
        assertEquals("https://dev.tail.ts.net/", parseHostUrl("https://dev.tail.ts.net:443/")?.base)
    }

    @Test
    fun tokenFragmentIsNotSaved() {
        val u = parseHostUrl("https://dev.tail.ts.net/#t=abc_DEF-123")!!
        assertEquals("https://dev.tail.ts.net/", u.base)
        assertEquals("https://dev.tail.ts.net/#t=abc_DEF-123", u.full)
    }

    @Test
    fun rejectsNonHttpsAndJunk() {
        assertNull(parseHostUrl(""))
        assertNull(parseHostUrl("http://dev.tail.ts.net/"))
        assertNull(parseHostUrl("javascript:alert(1)"))
        assertNull(parseHostUrl("file:///etc/passwd"))
        assertNull(parseHostUrl("https://user:pw@dev.tail.ts.net/"))
        assertNull(parseHostUrl("https:///nohost"))
        assertNull(parseHostUrl("dev tail"))
    }

    @Test
    fun sameOrigin() {
        val base = "https://dev.tail.ts.net/"
        assertTrue(isSameOrigin(base, "https://dev.tail.ts.net/assets/x.js"))
        assertTrue(isSameOrigin(base, "https://DEV.tail.ts.net:443/?a=1#t=x"))
        assertFalse(isSameOrigin(base, "http://dev.tail.ts.net/"))
        assertFalse(isSameOrigin(base, "https://dev.tail.ts.net:8443/"))
        assertFalse(isSameOrigin(base, "https://other.tail.ts.net/"))
        assertFalse(isSameOrigin(base, "https://dev.tail.ts.net.evil.example/"))
        assertFalse(isSameOrigin(base, "mailto:a@example.com"))
    }
}
