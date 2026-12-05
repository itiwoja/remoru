//! ストア層のエラー型。

/// ストア操作の結果型。
pub type Result<T> = std::result::Result<T, StoreError>;

/// redb 保存層のエラー。
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("データベースの操作に失敗しました: {0}")]
    Database(#[from] redb::DatabaseError),

    #[error("トランザクションの開始に失敗しました: {0}")]
    Transaction(#[from] redb::TransactionError),

    #[error("テーブルの操作に失敗しました: {0}")]
    Table(#[from] redb::TableError),

    #[error("ストレージの読み書きに失敗しました: {0}")]
    Storage(#[from] redb::StorageError),

    #[error("コミットに失敗しました: {0}")]
    Commit(#[from] redb::CommitError),

    #[error("DB ファイルを作れませんでした: {0}")]
    CreateFile(std::io::Error),

    #[error("JSON の変換に失敗しました: {0}")]
    Json(#[from] serde_json::Error),

    #[error("新しい remoru で作られた DB です（DB: {found}、対応版: {expected}）")]
    UnsupportedSchemaVersion { found: u32, expected: u32 },

    #[error("古い DB です。dump して入れ直してください")]
    OldSchemaVersion,

    #[error("キーが不正です: {0}")]
    InvalidKey(String),

    #[error("保存されているキーの形式が不正です: {0}")]
    CorruptKey(String),

    #[error("対象が見つかりません: {0}")]
    NotFound(String),

    #[error("同じブランチのワークツリーが既に存在します（repo={repo_id}, branch={branch}）")]
    WorktreeAlreadyExists {
        repo_id: String,
        branch: String,
        existing_session_id: String,
    },

    #[error("セッション ID が既に使われています: {0}")]
    SessionAlreadyExists(String),

    #[error("連番が上限に達しました")]
    SeqOverflow,

    #[error("不明なコマンドです: {0}")]
    UnknownCommand(String),

    #[error("出力の送り先で失敗しました: {0}")]
    Output(String),

    #[error("ストアタスクが停止しています")]
    Closed,

    #[error("ブロッキング処理の実行に失敗しました: {0}")]
    Join(String),

    #[error("ストアの処理が異常終了しました: {0}")]
    Panicked(String),
}
