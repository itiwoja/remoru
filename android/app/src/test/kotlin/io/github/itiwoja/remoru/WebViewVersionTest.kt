package io.github.itiwoja.remoru

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class WebViewVersionTest {
    @Test
    fun oldWebViewIsRejected() {
        assertFalse(isWebViewSupported("83.0.4103.106"))
        assertFalse(isWebViewSupported("110.0.5481.153"))
    }

    @Test
    fun currentWebViewIsAccepted() {
        assertTrue(isWebViewSupported("111.0.5563.116"))
        assertTrue(isWebViewSupported("146.0.7400.10"))
    }

    @Test
    fun unknownVersionIsTried() {
        assertTrue(isWebViewSupported(null))
        assertTrue(isWebViewSupported("dev"))
    }
}
