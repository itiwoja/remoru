//! ペアリングトークンの生成・読み込み・定数時間比較。
//!
//! 仕様は docs/design/01_requirements.md「セキュリティ」および
//! docs/design/03_architecture.md「配置」：
//! - 32 バイト乱数の BASE64URL（パディングなし）
//! - `<REMORU_DATA_DIR>/token` に 0600 で保存（データディレクトリは 0700）
//! - 比較は定数時間で行い、トークン自体はログに出さない

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use subtle::ConstantTimeEq;

use super::error::{GatewayError, Result};

/// トークンファイル名。
pub const TOKEN_FILE_NAME: &str = "token";

/// ペアリングトークンの乱数バイト長（32 バイト = 256 bit）。
const TOKEN_RANDOM_BYTES: usize = 32;

/// ペアリングトークン。
///
/// 誤ってログに出力されないよう `Debug` は伏せ字にし、`Display` は実装しない。
#[derive(Clone)]
pub struct PairingToken {
    value: String,
}

impl fmt::Debug for PairingToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingToken(<redacted>)")
    }
}

impl PairingToken {
    /// 32 バイトの暗号論的乱数から BASE64URL（パディングなし）のトークンを生成する。
    pub fn generate() -> Result<Self> {
        let mut bytes = [0u8; TOKEN_RANDOM_BYTES];
        getrandom::fill(&mut bytes).map_err(|e| GatewayError::Random(e.to_string()))?;
        Ok(Self {
            value: URL_SAFE_NO_PAD.encode(bytes),
        })
    }

    /// 既存の文字列からトークンを構築する。
    pub fn from_raw(value: impl Into<String>) -> Self {
        Self {
            value: value.into(),
        }
    }

    /// 候補文字列と定数時間で一致判定する。
    pub fn verify(&self, candidate: &str) -> bool {
        bool::from(self.value.as_bytes().ct_eq(candidate.as_bytes()))
    }

    /// 生のトークン文字列を返す（ファイル保存や CLI 表示用。ログに出さないこと）。
    pub fn as_str(&self) -> &str {
        &self.value
    }
}

/// データディレクトリ配下のトークンファイルパス（`<data_dir>/token`）を返す。
pub fn token_path(data_dir: &Path) -> PathBuf {
    data_dir.join(TOKEN_FILE_NAME)
}

/// `<data_dir>/token` を読む。無ければ新しく生成して 0600 で作成し、その値を返す。
///
/// データディレクトリが無ければ 0700（Unix）で作成する。
/// 既存のディレクトリ・トークンファイルがある場合は、所有者が実行ユーザー本人であることを検証し、
/// 権限が 0700 / 0600 でなければ補正してから読む。
pub fn load_or_create_token(data_dir: &Path) -> Result<PairingToken> {
    #[cfg(unix)]
    {
        load_or_create_token_for_uid(data_dir, current_uid())
    }
    #[cfg(not(unix))]
    {
        load_or_create_token_impl(data_dir)
    }
}

/// `conn.hello` ごとに候補を照合するトークンの照合源。
///
/// 本番の `serve` は [`TokenFileSource`]（ファイルを都度読み直す）を使う。
/// テストや CLI は [`PairingToken`] の実装をそのまま使える。
pub trait PairingTokenSource: Send + Sync {
    /// 候補文字列を照合する。失効済みなど全拒否すべきときは `false` を返す。
    fn verify(&self, candidate: &str) -> bool;
}

impl PairingTokenSource for PairingToken {
    fn verify(&self, candidate: &str) -> bool {
        PairingToken::verify(self, candidate)
    }
}

/// データディレクトリのトークンファイルを `conn.hello` のたびに読み直す照合源。
///
/// `remoru host token --reissue` / `--revoke` の結果が稼働中の `serve` にも即座に効く。
/// 空のファイル（失効済み）や読み込みに失敗した場合はすべての接続を拒否する。
pub struct TokenFileSource {
    data_dir: PathBuf,
}

impl TokenFileSource {
    /// 照合に使うデータディレクトリを指定して作る。
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }
}

impl PairingTokenSource for TokenFileSource {
    fn verify(&self, candidate: &str) -> bool {
        match load_token(&self.data_dir) {
            Ok(token) => token.verify(candidate),
            Err(source) => {
                // 失効済みで意図どおりのことも多いので warn に留める
                tracing::warn!(
                    data_dir = %self.data_dir.display(),
                    error = %source,
                    "トークンファイルを読めないため接続を拒否します（remoru host token --reissue で復帰）"
                );
                false
            }
        }
    }
}

/// 既存の `<data_dir>/token` を読み込む。
///
/// Unix ではデータディレクトリとトークンファイルの所有者が実行ユーザー本人であることを検証し、
/// 権限が 0700 / 0600 でなければ補正してから読む。
pub fn load_token(data_dir: &Path) -> Result<PairingToken> {
    #[cfg(unix)]
    {
        load_token_for_uid(data_dir, current_uid())
    }
    #[cfg(not(unix))]
    {
        read_token_file_basic(&token_path(data_dir))
    }
}

#[cfg(unix)]
pub(super) fn current_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

#[cfg(unix)]
pub(super) fn load_or_create_token_for_uid(
    data_dir: &Path,
    expected_uid: u32,
) -> Result<PairingToken> {
    let dir_file = ensure_and_open_data_dir_for_uid(data_dir, expected_uid)?;

    let path = token_path(data_dir);
    match verify_and_read_token_file_in_dir(&dir_file, &path, expected_uid) {
        Ok(token) => return Ok(token),
        Err(GatewayError::IoPath { source, .. }) if source.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let token = PairingToken::generate()?;

    match write_new_token_file_in_dir(&dir_file, data_dir, &path, &token) {
        Ok(()) => {
            // 新規作成したファイルも検証済みディレクトリ FD から開き直して同じ検査・読み込みを行う
            verify_and_read_token_file_in_dir(&dir_file, &path, expected_uid)
        }
        Err(GatewayError::IoPath { source, .. }) if source.kind() == ErrorKind::AlreadyExists => {
            // 並列起動で他方が先に作った場合は既存ファイルを検証・補正してから読み直す
            verify_and_read_token_file_in_dir(&dir_file, &path, expected_uid)
        }
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
pub(super) fn load_token_for_uid(data_dir: &Path, expected_uid: u32) -> Result<PairingToken> {
    let dir_file = open_and_verify_dir_for_uid(data_dir, expected_uid)?;
    verify_and_read_token_file_in_dir(&dir_file, &token_path(data_dir), expected_uid)
}

#[cfg(unix)]
fn ensure_and_open_data_dir_for_uid(data_dir: &Path, expected_uid: u32) -> Result<File> {
    match open_and_verify_dir_for_uid(data_dir, expected_uid) {
        Ok(dir_file) => Ok(dir_file),
        Err(GatewayError::IoPath { source, .. }) if source.kind() == ErrorKind::NotFound => {
            create_data_dir(data_dir)?;
            open_and_verify_dir_for_uid(data_dir, expected_uid)
        }
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
pub(super) fn open_and_verify_dir_for_uid(data_dir: &Path, expected_uid: u32) -> Result<File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

    use nix::errno::Errno;
    use nix::fcntl::OFlag;

    // 末尾スラッシュがあると O_NOFOLLOW でもシンボリックリンクが辿られるため正規化する
    let open_path = data_dir.components().as_path();
    let dir_file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW).bits())
        .open(open_path)
        .map_err(|source| match source.raw_os_error() {
            Some(code) if code == Errno::ELOOP as i32 || code == Errno::ENOTDIR as i32 => {
                GatewayError::InvalidPathKind {
                    path: data_dir.to_path_buf(),
                    expected: "ディレクトリ",
                }
            }
            _ => GatewayError::IoPath {
                path: data_dir.to_path_buf(),
                source,
            },
        })?;

    let meta = dir_file.metadata().map_err(|source| GatewayError::IoPath {
        path: data_dir.to_path_buf(),
        source,
    })?;
    if !meta.is_dir() {
        return Err(GatewayError::InvalidPathKind {
            path: data_dir.to_path_buf(),
            expected: "ディレクトリ",
        });
    }
    let actual_uid = meta.uid();
    if actual_uid != expected_uid {
        return Err(GatewayError::InvalidOwner {
            path: data_dir.to_path_buf(),
            expected_uid,
            actual_uid,
        });
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode != 0o700 {
        dir_file
            .set_permissions(fs::Permissions::from_mode(0o700))
            .map_err(|source| GatewayError::IoPath {
                path: data_dir.to_path_buf(),
                source,
            })?;
        tracing::warn!(
            path = %data_dir.display(),
            previous_mode = format_args!("{mode:04o}"),
            "データディレクトリの権限が 0700 ではなかったため 0700 に補正しました"
        );
    }
    Ok(dir_file)
}

#[cfg(unix)]
pub(super) fn verify_and_read_token_file_in_dir(
    dir_file: &File,
    display_path: &Path,
    expected_uid: u32,
) -> Result<PairingToken> {
    use nix::errno::Errno;
    use nix::fcntl::{OFlag, openat};
    use nix::sys::stat::Mode;

    // 検証済みディレクトリ FD に対してシンボリックリンクを追跡せず開き、
    // FIFO などでブロックしないよう O_NONBLOCK も付与する
    let fd = openat(
        dir_file,
        TOKEN_FILE_NAME,
        OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | OFlag::O_NONBLOCK,
        Mode::empty(),
    )
    .map_err(|errno| match errno {
        Errno::ELOOP | Errno::EISDIR => GatewayError::InvalidPathKind {
            path: display_path.to_path_buf(),
            expected: "通常ファイル",
        },
        other => GatewayError::IoPath {
            path: display_path.to_path_buf(),
            source: std::io::Error::from(other),
        },
    })?;

    let mut file = File::from(fd);
    verify_and_read_opened_token_file(&mut file, display_path, expected_uid)
}

#[cfg(unix)]
pub(super) fn verify_and_read_token_file_for_uid(
    path: &Path,
    expected_uid: u32,
) -> Result<PairingToken> {
    use std::os::unix::fs::OpenOptionsExt;

    use nix::errno::Errno;
    use nix::fcntl::OFlag;

    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
        .map_err(|source| match source.raw_os_error() {
            Some(code) if code == Errno::ELOOP as i32 || code == Errno::EISDIR as i32 => {
                GatewayError::InvalidPathKind {
                    path: path.to_path_buf(),
                    expected: "通常ファイル",
                }
            }
            _ => GatewayError::IoPath {
                path: path.to_path_buf(),
                source,
            },
        })?;
    verify_and_read_opened_token_file(&mut file, path, expected_uid)
}

#[cfg(unix)]
fn verify_and_read_opened_token_file(
    file: &mut File,
    display_path: &Path,
    expected_uid: u32,
) -> Result<PairingToken> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let fd_meta = file.metadata().map_err(|source| GatewayError::IoPath {
        path: display_path.to_path_buf(),
        source,
    })?;
    if !fd_meta.is_file() {
        return Err(GatewayError::InvalidPathKind {
            path: display_path.to_path_buf(),
            expected: "通常ファイル",
        });
    }
    let fd_uid = fd_meta.uid();
    if fd_uid != expected_uid {
        return Err(GatewayError::InvalidOwner {
            path: display_path.to_path_buf(),
            expected_uid,
            actual_uid: fd_uid,
        });
    }
    let fd_mode = fd_meta.permissions().mode() & 0o7777;
    if fd_mode != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|source| GatewayError::IoPath {
                path: display_path.to_path_buf(),
                source,
            })?;
        tracing::warn!(
            path = %display_path.display(),
            previous_mode = format_args!("{fd_mode:04o}"),
            "トークンファイルの権限が 0600 ではなかったため 0600 に補正しました"
        );
    }

    read_token_from_file(file, display_path)
}

#[cfg(not(unix))]
fn load_or_create_token_impl(data_dir: &Path) -> Result<PairingToken> {
    let path = token_path(data_dir);
    match read_token_file_basic(&path) {
        Ok(token) => return Ok(token),
        Err(GatewayError::IoPath { source, .. }) if source.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    if !data_dir.exists() {
        create_data_dir(data_dir)?;
    }
    let token = PairingToken::generate()?;

    match write_new_token_file(data_dir, &path, &token) {
        Ok(()) => Ok(token),
        Err(GatewayError::IoPath { source, .. }) if source.kind() == ErrorKind::AlreadyExists => {
            read_token_file_basic(&path)
        }
        Err(err) => Err(err),
    }
}

#[cfg(not(unix))]
fn read_token_file_basic(path: &Path) -> Result<PairingToken> {
    let mut file = File::open(path).map_err(|source| GatewayError::IoPath {
        path: path.to_path_buf(),
        source,
    })?;
    read_token_from_file(&mut file, path)
}

fn read_token_from_file(file: &mut File, path: &Path) -> Result<PairingToken> {
    let mut raw = String::new();
    file.read_to_string(&mut raw)
        .map_err(|source| GatewayError::IoPath {
            path: path.to_path_buf(),
            source,
        })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(GatewayError::InvalidTokenFile {
            path: path.to_path_buf(),
        });
    }
    Ok(PairingToken::from_raw(trimmed.to_string()))
}

fn create_data_dir(data_dir: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(data_dir)
        .map_err(|source| GatewayError::IoPath {
            path: data_dir.to_path_buf(),
            source,
        })
}

/// 検証済みディレクトリ FD 内に一時ファイルを 0600 で作成し、`linkat` で原子的に配置する。
/// すでに配置済みなら `ErrorKind::AlreadyExists` を返す。
#[cfg(unix)]
fn write_new_token_file_in_dir(
    dir_file: &File,
    data_dir: &Path,
    path: &Path,
    token: &PairingToken,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    use nix::fcntl::{AtFlags, OFlag, openat};
    use nix::sys::stat::Mode;
    use nix::unistd::{UnlinkatFlags, linkat, unlinkat};

    let mut suffix_bytes = [0u8; 8];
    getrandom::fill(&mut suffix_bytes).map_err(|e| GatewayError::Random(e.to_string()))?;
    let tmp_name = format!(".token.tmp.{}", URL_SAFE_NO_PAD.encode(suffix_bytes));
    let tmp_path = data_dir.join(&tmp_name);

    let write_res = (|| -> Result<()> {
        let fd = openat(
            dir_file,
            tmp_name.as_str(),
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
        .map_err(|errno| GatewayError::IoPath {
            path: tmp_path.clone(),
            source: std::io::Error::from(errno),
        })?;
        let mut file = File::from(fd);

        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|source| GatewayError::IoPath {
                path: tmp_path.clone(),
                source,
            })?;
        writeln!(file, "{}", token.as_str()).map_err(|source| GatewayError::IoPath {
            path: tmp_path.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| GatewayError::IoPath {
            path: tmp_path.clone(),
            source,
        })?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = unlinkat(dir_file, tmp_name.as_str(), UnlinkatFlags::NoRemoveDir);
        return Err(err);
    }

    let link_res = linkat(
        dir_file,
        tmp_name.as_str(),
        dir_file,
        TOKEN_FILE_NAME,
        AtFlags::empty(),
    );
    let _ = unlinkat(dir_file, tmp_name.as_str(), UnlinkatFlags::NoRemoveDir);

    match link_res {
        Ok(()) => Ok(()),
        Err(errno) => {
            let source = std::io::Error::from(errno);
            if source.kind() == ErrorKind::Unsupported {
                // hard_link 非対応のファイルシステム向けフォールバック
                write_token_file_direct_in_dir(dir_file, path, token)
            } else {
                Err(GatewayError::IoPath {
                    path: path.to_path_buf(),
                    source,
                })
            }
        }
    }
}

#[cfg(unix)]
fn write_token_file_direct_in_dir(
    dir_file: &File,
    path: &Path,
    token: &PairingToken,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    use nix::fcntl::{OFlag, openat};
    use nix::sys::stat::Mode;

    let fd = openat(
        dir_file,
        TOKEN_FILE_NAME,
        OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        Mode::from_bits_truncate(0o600),
    )
    .map_err(|errno| GatewayError::IoPath {
        path: path.to_path_buf(),
        source: std::io::Error::from(errno),
    })?;
    let mut file = File::from(fd);

    file.set_permissions(fs::Permissions::from_mode(0o600))
        .map_err(|source| GatewayError::IoPath {
            path: path.to_path_buf(),
            source,
        })?;
    writeln!(file, "{}", token.as_str()).map_err(|source| GatewayError::IoPath {
        path: path.to_path_buf(),
        source,
    })?;
    file.sync_all().map_err(|source| GatewayError::IoPath {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

/// 一時ファイルへ書き出してから `hard_link` で原子的に配置する（非 Unix 向け）。
/// すでに配置済みなら `ErrorKind::AlreadyExists` を返す。
#[cfg(not(unix))]
fn write_new_token_file(data_dir: &Path, path: &Path, token: &PairingToken) -> Result<()> {
    let mut suffix_bytes = [0u8; 8];
    getrandom::fill(&mut suffix_bytes).map_err(|e| GatewayError::Random(e.to_string()))?;
    let tmp_name = format!(".token.tmp.{}", URL_SAFE_NO_PAD.encode(suffix_bytes));
    let tmp_path = data_dir.join(tmp_name);

    let write_res = (|| -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        let mut file = opts
            .open(&tmp_path)
            .map_err(|source| GatewayError::IoPath {
                path: tmp_path.clone(),
                source,
            })?;

        writeln!(file, "{}", token.as_str()).map_err(|source| GatewayError::IoPath {
            path: tmp_path.clone(),
            source,
        })?;
        file.sync_all().map_err(|source| GatewayError::IoPath {
            path: tmp_path.clone(),
            source,
        })?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    let link_res = fs::hard_link(&tmp_path, path);
    let _ = fs::remove_file(&tmp_path);

    match link_res {
        Ok(()) => Ok(()),
        Err(source) if source.kind() == ErrorKind::Unsupported => {
            // hard_link 非対応のファイルシステム向けフォールバック
            write_token_file_direct(path, token)
        }
        Err(source) => Err(GatewayError::IoPath {
            path: path.to_path_buf(),
            source,
        }),
    }
}

#[cfg(not(unix))]
fn write_token_file_direct(path: &Path, token: &PairingToken) -> Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    let mut file = opts.open(path).map_err(|source| GatewayError::IoPath {
        path: path.to_path_buf(),
        source,
    })?;
    writeln!(file, "{}", token.as_str()).map_err(|source| GatewayError::IoPath {
        path: path.to_path_buf(),
        source,
    })?;
    file.sync_all().map_err(|source| GatewayError::IoPath {
        path: path.to_path_buf(),
        source,
    })?;
    Ok(())
}

/// トークンファイルを新しいトークンに原子的に置き換える（`remoru host token --reissue`）。
///
/// 一時ファイルに書いてから `rename` で置き換えるため、読み込み側が途中の内容を見ない。
/// 稼働中の `serve` は [`TokenFileSource`] が次の `conn.hello` から新しい値を使う。
pub fn replace_token(data_dir: &Path, token: &PairingToken) -> Result<()> {
    replace_token_contents(data_dir, Some(token.as_str()))
}

/// トークンファイルを空にして失効状態にする（`remoru host token --revoke`）。
///
/// ファイルを削除すると [`load_or_create_token`] が勝手に新しく作ってしまうため、
/// 失効には空ファイルを使う。復帰は `replace_token`（`--reissue`）。
pub fn revoke_token(data_dir: &Path) -> Result<()> {
    replace_token_contents(data_dir, None)
}

fn replace_token_contents(data_dir: &Path, contents: Option<&str>) -> Result<()> {
    #[cfg(unix)]
    {
        let dir_file = ensure_and_open_data_dir_for_uid(data_dir, current_uid())?;
        replace_token_file_in_dir(&dir_file, data_dir, contents)
    }
    #[cfg(not(unix))]
    {
        if !data_dir.exists() {
            create_data_dir(data_dir)?;
        }
        replace_token_file_basic(&token_path(data_dir), contents)
    }
}

/// 検証済みディレクトリ FD 内に一時ファイルを 0600 で作り、`rename` で原子的に置き換える。
#[cfg(unix)]
fn replace_token_file_in_dir(
    dir_file: &File,
    data_dir: &Path,
    contents: Option<&str>,
) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    use nix::fcntl::{OFlag, openat};
    use nix::sys::stat::Mode;
    use nix::unistd::{UnlinkatFlags, unlinkat};

    let mut suffix_bytes = [0u8; 8];
    getrandom::fill(&mut suffix_bytes).map_err(|e| GatewayError::Random(e.to_string()))?;
    let tmp_name = format!(".token.tmp.{}", URL_SAFE_NO_PAD.encode(suffix_bytes));
    let tmp_path = data_dir.join(&tmp_name);
    let path = token_path(data_dir);

    let write_res = (|| -> Result<()> {
        let fd = openat(
            dir_file,
            tmp_name.as_str(),
            OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
            Mode::from_bits_truncate(0o600),
        )
        .map_err(|errno| GatewayError::IoPath {
            path: tmp_path.clone(),
            source: std::io::Error::from(errno),
        })?;
        let mut file = File::from(fd);

        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|source| GatewayError::IoPath {
                path: tmp_path.clone(),
                source,
            })?;
        if let Some(contents) = contents {
            writeln!(file, "{contents}").map_err(|source| GatewayError::IoPath {
                path: tmp_path.clone(),
                source,
            })?;
        }
        file.sync_all().map_err(|source| GatewayError::IoPath {
            path: tmp_path.clone(),
            source,
        })?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = unlinkat(dir_file, tmp_name.as_str(), UnlinkatFlags::NoRemoveDir);
        return Err(err);
    }

    // 同じファイルシステム内の rename は原子的で、読み込み側が途中の内容を見ない
    if let Err(source) = fs::rename(&tmp_path, &path) {
        let _ = unlinkat(dir_file, tmp_name.as_str(), UnlinkatFlags::NoRemoveDir);
        return Err(GatewayError::IoPath { path, source });
    }
    Ok(())
}

/// 一時ファイルへ書き出してから `fs::rename` で原子的に置き換える（非 Unix 向け）。
#[cfg(not(unix))]
fn replace_token_file_basic(path: &Path, contents: Option<&str>) -> Result<()> {
    let data_dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut suffix_bytes = [0u8; 8];
    getrandom::fill(&mut suffix_bytes).map_err(|e| GatewayError::Random(e.to_string()))?;
    let tmp_name = format!(".token.tmp.{}", URL_SAFE_NO_PAD.encode(suffix_bytes));
    let tmp_path = data_dir.join(&tmp_name);

    let write_res = (|| -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        let mut file = opts
            .open(&tmp_path)
            .map_err(|source| GatewayError::IoPath {
                path: tmp_path.clone(),
                source,
            })?;
        if let Some(contents) = contents {
            writeln!(file, "{contents}").map_err(|source| GatewayError::IoPath {
                path: tmp_path.clone(),
                source,
            })?;
        }
        file.sync_all().map_err(|source| GatewayError::IoPath {
            path: tmp_path.clone(),
            source,
        })?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(source) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(GatewayError::IoPath {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(())
}
