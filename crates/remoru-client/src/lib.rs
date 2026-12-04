//! remoru-client（exe）のライブラリ部分。統合テストから conn・config・state を呼ぶために分ける。
//! 構成は docs/design/03_architecture.md「コードの構成」。

pub mod app;
pub mod config;
pub mod conn;
pub mod i18n;
pub mod i18n_ident;
pub mod state;
pub mod strings;
pub mod theme;

/// Slint の生成コード。生成コードが `#[allow(unsafe_code)]` を使うので、ここだけ deny を緩める。
#[allow(unsafe_code)]
pub mod ui {
    slint::include_modules!();
}
