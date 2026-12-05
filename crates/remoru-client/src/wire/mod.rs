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
