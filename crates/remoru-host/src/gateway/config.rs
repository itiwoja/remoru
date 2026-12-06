//! ゲートウェイの設定と環境変数の読み込み。
//!
//! 仕様は docs/design/03_architecture.md「配置」および docs/design/05_api.md「共通」。

use std::path::PathBuf;
use std::time::Duration;

use super::error::{GatewayError, Result};

/// WebSocket の待ち受けパス。
pub const WS_PATH: &str = "/remoru";

/// 待ち受けポートの環境変数名。
pub const ENV_PORT: &str = "REMORU_PORT";

/// データディレクトリの環境変数名。
pub const ENV_DATA_DIR: &str = "REMORU_DATA_DIR";

/// データディレクトリ内の DB ファイル名（`<data_dir>/remoru.redb`）。
pub const DB_FILE_NAME: &str = "remoru.redb";

/// 既定の待ち受けポート。
pub const DEFAULT_PORT: u16 = 4649;

/// `conn.hello` の既定タイムアウト（10 秒）。
pub const DEFAULT_HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// keepalive の ping 送信間隔（既定 30 秒）。
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(30);

/// keepalive で連続して pong が返らない許容回数（既定 2 回）。
pub const DEFAULT_MAX_MISSED_PONGS: u32 = 2;

/// `host.status` の定期送信間隔（既定 25 秒）。
/// Web は WebSocket の ping を見られないので、これを生存の目印にする（docs/design/05_api.md「共通」）。
pub const DEFAULT_STATUS_INTERVAL: Duration = Duration::from_secs(25);

/// WebSocket への 1 回の送信待ち上限（既定 10 秒）。
pub const DEFAULT_SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// session 向けチャネルが満杯のときの送信待ち上限（既定 10 秒）。
pub const DEFAULT_INBOUND_SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// 受信チャネルの既定バッファサイズ。
pub const DEFAULT_INBOUND_CAPACITY: usize = 256;

/// 送信チャネルの既定バッファサイズ。
pub const DEFAULT_OUTBOUND_CAPACITY: usize = 256;

/// ホストからの送信キューが詰まっているときに待つ上限（既定 5 秒）。超えたらその接続を切る。
pub const DEFAULT_ENQUEUE_TIMEOUT: Duration = Duration::from_secs(5);

/// 認証前（`conn.hello` 待ち）の同時接続数の既定上限。
pub const DEFAULT_MAX_PENDING_AUTH: usize = 16;

/// 2 MiB の内容が JSON エスケープで最大 6 倍になっても余裕を持てる上限（13 MiB）。
pub const MAX_MESSAGE_SIZE: usize = 13 * 1024 * 1024;

/// WebSocket で受け取る 1 フレームの上限。メッセージ上限と同じにする。
///
/// クライアントは `file.save` の 2MB の内容を 1 フレームで送るので、これが小さいと
/// 届く前に切断されて保存できない（エラーも残らない）。
pub const MAX_FRAME_SIZE: usize = MAX_MESSAGE_SIZE;

/// ゲートウェイの動作設定。
///
/// テストで短い待ち時間を指定できるよう、各種タイムアウト・間隔を構造体で保持する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayConfig {
    /// 接続後に `conn.hello` を待つ時間（既定 10 秒）
    pub hello_timeout: Duration,
    /// ping を送る間隔（既定 30 秒）
    pub ping_interval: Duration,
    /// 連続して pong が返らない場合に切断する回数（既定 2 回）
    pub max_missed_pongs: u32,
    /// `host.status` を定期送信する間隔（既定 60 秒）
    pub status_interval: Duration,
    /// WebSocket への 1 回の送信（応答・通常送信・ping・SUPERSEDED・Close）の上限時間（既定 10 秒）
    pub send_timeout: Duration,
    /// session 向けチャネルが満杯のときの送信待ち上限時間（既定 10 秒）
    pub inbound_send_timeout: Duration,
    /// 認証後に受け取った `Envelope` を session 側へ渡すチャネル容量
    pub inbound_capacity: usize,
    /// ホストから現在のクライアントへ送るチャネル容量
    pub outbound_capacity: usize,
    /// 送信キューが詰まっているときに待つ上限時間（既定 5 秒）。超えたらその接続を切る
    pub enqueue_timeout: Duration,
    /// 認証前（`conn.hello` 待ち）の同時接続数の上限（既定 16）。超えたら即座に断る
    pub max_pending_auth: usize,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            hello_timeout: DEFAULT_HELLO_TIMEOUT,
            ping_interval: DEFAULT_PING_INTERVAL,
            max_missed_pongs: DEFAULT_MAX_MISSED_PONGS,
            status_interval: DEFAULT_STATUS_INTERVAL,
            send_timeout: DEFAULT_SEND_TIMEOUT,
            inbound_send_timeout: DEFAULT_INBOUND_SEND_TIMEOUT,
            inbound_capacity: DEFAULT_INBOUND_CAPACITY,
            outbound_capacity: DEFAULT_OUTBOUND_CAPACITY,
            enqueue_timeout: DEFAULT_ENQUEUE_TIMEOUT,
            max_pending_auth: DEFAULT_MAX_PENDING_AUTH,
        }
    }
}

/// 環境変数 `REMORU_PORT` から待ち受けポートを読む（未設定・空なら既定値 4649）。
pub fn port_from_env() -> Result<u16> {
    parse_port_env(std::env::var(ENV_PORT).ok().as_deref())
}

/// ポート環境変数の文字列を解釈する（テスト用ヘルパー兼用）。
pub(super) fn parse_port_env(raw: Option<&str>) -> Result<u16> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(DEFAULT_PORT);
    };
    raw.parse::<u16>().map_err(|_| GatewayError::InvalidEnv {
        name: ENV_PORT,
        value: raw.to_string(),
    })
}

/// 環境変数 `REMORU_DATA_DIR` からデータディレクトリを決める（未設定・空なら `~/.local/share/remoru`）。
pub fn data_dir_from_env() -> Result<PathBuf> {
    let env_dir = std::env::var_os(ENV_DATA_DIR).filter(|v| !v.is_empty());
    let home_dir = std::env::var_os("HOME").filter(|v| !v.is_empty());
    resolve_data_dir(env_dir.map(PathBuf::from), home_dir.map(PathBuf::from))
}

/// データディレクトリの解決ロジック（テスト用ヘルパー兼用）。
pub(super) fn resolve_data_dir(
    env_dir: Option<PathBuf>,
    home_dir: Option<PathBuf>,
) -> Result<PathBuf> {
    if let Some(dir) = env_dir {
        return Ok(dir);
    }
    let home = home_dir.ok_or(GatewayError::MissingHomeDir)?;
    Ok(home.join(".local").join("share").join("remoru"))
}
