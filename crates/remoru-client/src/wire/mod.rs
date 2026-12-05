//! Slint のコールバックの結線。領域ごとに 1 ファイルで `bind(window, ctx)` を持つ。
//! Slint に触るのは `wire/`・`view/`・main.rs だけ。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::mpsc::UnboundedSender;

use crate::app::AppModel;
use crate::conn::ConnCommand;

pub mod composer;
pub mod files;
pub mod layout;
pub mod modals;
pub mod sidebar;
pub mod signin;
pub mod thread;

/// 結線に渡す共有物。
#[derive(Clone)]
pub struct Ctx {
    pub model: Arc<Mutex<AppModel>>,
    pub cmd_tx: UnboundedSender<ConnCommand>,
    pub config_path: Option<PathBuf>,
}

/// 設定を `config.toml` に保存する（一時ファイル＋rename は `config::save`）。
pub fn save_config(ctx: &Ctx, config: &crate::config::Config) {
    let Some(path) = &ctx.config_path else {
        tracing::warn!("設定ファイルの保存先が未確定のため保存を省略しました");
        return;
    };
    if let Err(err) = crate::config::save(path, config) {
        tracing::warn!(error = %err, "設定ファイルの保存に失敗しました");
    }
}
