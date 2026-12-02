//! ゲートウェイ層のエラー型。

use std::path::PathBuf;

/// ゲートウェイ操作の結果型。
pub type Result<T> = std::result::Result<T, GatewayError>;

/// ゲートウェイの初期化・起動・トークン管理で起きるエラー。
#[derive(Debug, thiserror::Error)]
pub enum GatewayError {
    #[error("入出力エラーが発生しました（パス: {path}）: {source}")]
    IoPath {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("ネットワークの入出力エラーが発生しました: {0}")]
    Io(#[from] std::io::Error),

    #[error("乱数の生成に失敗しました: {0}")]
    Random(String),

    #[error("トークンファイルの内容が不正です（パス: {path}）")]
    InvalidTokenFile { path: PathBuf },

    #[error(
        "パス {path} の所有者が実行ユーザー（uid={expected_uid}）と一致しません（実際の所有者: uid={actual_uid}）"
    )]
    InvalidOwner {
        path: PathBuf,
        expected_uid: u32,
        actual_uid: u32,
    },

    #[error("パス {path} の種別が不正です（{expected} である必要があります）")]
    InvalidPathKind {
        path: PathBuf,
        expected: &'static str,
    },

    #[error("環境変数 {name} の値が不正です: {value}")]
    InvalidEnv { name: &'static str, value: String },

    #[error("データディレクトリの既定パスを決定できません（HOME 環境変数が未設定です）")]
    MissingHomeDir,
}
