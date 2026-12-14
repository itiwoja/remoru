package io.github.itiwoja.remoru

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class NetworkTrackerTest {
    @Test
    fun ignoresInitialNotificationAndUnchangedCapabilities() {
        val tracker = NetworkChangeTracker()
        val wifi = NetworkSnapshot(networkHandle = 1L, hasVpn = false, validated = true)

        assertFalse(tracker.onUpdate(wifi))
        assertFalse(tracker.onUpdate(wifi))
    }

    @Test
    fun detectsNetworkSwitchAndVpnToggle() {
        val tracker = NetworkChangeTracker()
        val wifi = NetworkSnapshot(networkHandle = 1L, hasVpn = false, validated = true)
        val wifiWithVpn = NetworkSnapshot(networkHandle = 1L, hasVpn = true, validated = true)
        val cellularWithVpn = NetworkSnapshot(networkHandle = 2L, hasVpn = true, validated = true)

        assertFalse(tracker.onUpdate(wifi))
        assertTrue(tracker.onUpdate(wifiWithVpn))
        assertFalse(tracker.onUpdate(wifiWithVpn))
        assertTrue(tracker.onUpdate(cellularWithVpn))
    }

    @Test
    fun detectsRecoveryAfterLost() {
        val tracker = NetworkChangeTracker()
        val wifi = NetworkSnapshot(networkHandle = 1L, hasVpn = true, validated = true)

        assertFalse(tracker.onUpdate(wifi))
        tracker.onLost(999L) // 別のネットワークの切断は無視
        assertFalse(tracker.onUpdate(wifi))

        tracker.onLost(1L)
        assertTrue(tracker.onUpdate(wifi))
    }

    @Test
    fun resetRestartsInitialIgnore() {
        val tracker = NetworkChangeTracker()
        val wifi = NetworkSnapshot(networkHandle = 1L, hasVpn = false, validated = true)

        assertFalse(tracker.onUpdate(wifi))
        tracker.reset()
        assertFalse(tracker.onUpdate(wifi))
    }
}
