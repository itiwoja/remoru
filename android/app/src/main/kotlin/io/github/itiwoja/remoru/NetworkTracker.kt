package io.github.itiwoja.remoru

/**
 * 監視している既定ネットワークの状態。
 * 電波強度や帯域など再接続と無関係な変化で連打しないよう、接続先や VPN・疎通の有無だけを持つ。
 */
data class NetworkSnapshot(
    val networkHandle: Long,
    val hasVpn: Boolean,
    val validated: Boolean,
)

/**
 * 既定ネットワークの変化を追跡し、再接続・自動再読み込みを走らせるべきタイミングだけ true を返す。
 * - コールバック登録直後の最初の通知は現在状態の記録だけにして無視する。
 * - その後、ネットワークの切り替わり・VPN（Tailscale 等）の着脱・切断からの復帰で true を返す。
 */
class NetworkChangeTracker {
    private var initialized = false
    private var last: NetworkSnapshot? = null

    fun reset() {
        initialized = false
        last = null
    }

    fun onUpdate(snapshot: NetworkSnapshot): Boolean {
        if (!initialized) {
            initialized = true
            last = snapshot
            return false
        }
        if (last == snapshot) return false
        last = snapshot
        return true
    }

    fun onLost(networkHandle: Long) {
        if (last?.networkHandle == networkHandle) {
            last = null
        }
    }
}
