//! remoru-client（exe）のライブラリ部分。統合テストから conn・config・state を呼ぶために分ける。
//! 構成は docs/design/03_architecture.md「コードの構成」。

pub mod app;
pub mod composer;
pub mod config;
pub mod conn;
pub mod editor;
pub mod file_editor;
pub mod files;
pub mod i18n;
pub mod i18n_ident;
pub mod layout;
pub mod links;
pub mod main_model;
pub mod modals;
pub mod models;
pub mod notification;
pub mod os_notify;
pub mod rpc;
pub mod sidebar;
pub mod signin;
pub mod state;
pub mod strings;
pub mod theme;
pub mod thread;
pub mod view;
pub mod wire;

/// Slint の生成コード。生成コードが `#[allow(unsafe_code)]` を使うので、ここだけ deny を緩める。
#[allow(unsafe_code)]
pub mod ui {
    slint::include_modules!();
}
