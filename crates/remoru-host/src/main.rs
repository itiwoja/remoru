//! remoru ホスト。設計は docs/design/03_architecture.md。

mod export_fs;
mod filesvc;
mod gateway;
mod gitops;
mod harness;
mod id;
mod install;
mod session;
mod store;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use gateway::config::{DB_FILE_NAME, GatewayConfig, data_dir_from_env, port_from_env};
use gateway::error::{GatewayError, Result};
use gateway::token::{
    PairingToken, TokenFileSource, load_or_create_token, replace_token, revoke_token, token_path,
};
use gateway::web::{INDEX_PATH, SharedWebSource, WebAssets};
use gateway::{GatewayState, HostInfoProvider, bind_listeners, serve};
use rust_embed::RustEmbed;
use store::handle::StoreHandle;

#[derive(Parser)]
#[command(name = "remoru", version)]
struct Cli {
    #[command(subcommand)]
    command: Top,
}

#[derive(Subcommand)]
enum Top {
    /// ホストの操作
    Host {
        #[command(subcommand)]
        command: HostCmd,
    },
}

#[derive(Subcommand)]
enum HostCmd {
    /// 本体。systemd から起動する
    Serve,
    /// systemd の unit・データディレクトリ・トークンなどを整える（`sudo` で実行する）
    Install {
        /// 待ち受けポート（unit の REMORU_PORT に書く。既定 4649）
        #[arg(long)]
        port: Option<u16>,
        /// データディレクトリ（unit の REMORU_DATA_DIR に書く。既定 ~/.local/share/remoru）
        #[arg(long)]
        data_dir: Option<std::path::PathBuf>,
        /// リポジトリの保存先（既定 ~/remoru/repos）
        #[arg(long)]
        repos_root: Option<std::path::PathBuf>,
        /// tailscale serve だけを省く（サービスは起動する）。公開するコマンドを表示する
        #[arg(long)]
        no_serve: bool,
        /// WSL2 の Windows タスク（Remoru Host (WSL)）を登録しない
        #[arg(long)]
        no_wsl_task: bool,
    },
    /// （内部用）実行者の権限でデータディレクトリ・DB・トークンを整える。`install` が呼ぶ
    #[command(hide = true)]
    InstallUserStep {
        #[arg(long)]
        data_dir: std::path::PathBuf,
        #[arg(long)]
        repos_root: std::path::PathBuf,
        /// 稼働中のサービスがある（repos_root を変えるなら止めてもらう）
        #[arg(long)]
        service_running: bool,
    },
    /// DB を JSON Lines で出力する
    Dump {
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// スレッドを Markdown に出力する
    Export {
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// DB の整合性を検査する
    Verify,
    /// ペアリングトークンの表示・再発行・失効・リンク出力
    Token {
        /// トークンを表示する（無ければ新規作成する）
        #[arg(long, conflicts_with_all = ["reissue", "revoke", "link"])]
        show: bool,
        /// 新しいトークンを発行し、以前のものを使えなくする
        #[arg(long, conflicts_with_all = ["show", "revoke", "link"])]
        reissue: bool,
        /// トークンを失効させ、以降の接続をすべて拒否する（--reissue で復帰）
        #[arg(long, conflicts_with_all = ["show", "reissue", "link"])]
        revoke: bool,
        /// トークン付きの Web リンクを出力する
        #[arg(long, conflicts_with_all = ["show", "reissue", "revoke"])]
        link: bool,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("REMORU_LOG_LEVEL")
                .unwrap_or_else(|_| "info".into()),
        )
        .init();
    match Cli::parse().command {
        Top::Host {
            command: HostCmd::Dump { out },
        } => return run_maintenance("dump", out).await,
        Top::Host {
            command: HostCmd::Export { out },
        } => return run_maintenance("export", out).await,
        Top::Host {
            command: HostCmd::Verify,
        } => return run_maintenance("verify", None).await,
        Top::Host {
            command: HostCmd::Serve,
        } => {
            if let Err(err) = run_serve().await {
                tracing::error!(error = %err, "serve を起動できませんでした");
                return ExitCode::FAILURE;
            }
        }
        Top::Host {
            command:
                HostCmd::Install {
                    port,
                    data_dir,
                    repos_root,
                    no_serve,
                    no_wsl_task,
                },
        } => {
            let opts = install::InstallOptions {
                port,
                data_dir,
                repos_root,
                no_serve,
                no_wsl_task,
            };
            return match install::run(&install::RealSystem, &opts).await {
                Ok(lines) => {
                    for line in lines {
                        println!("{line}");
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("install を中断しました: {err}");
                    ExitCode::FAILURE
                }
            };
        }
        Top::Host {
            command:
                HostCmd::InstallUserStep {
                    data_dir,
                    repos_root,
                    service_running,
                },
        } => {
            return run_install_user_step(&data_dir, &repos_root, service_running).await;
        }
        Top::Host {
            command:
                HostCmd::Token {
                    show,
                    reissue,
                    revoke,
                    link,
                },
        } => {
            return run_token(show, reissue, revoke, link);
        }
    }
    ExitCode::SUCCESS
}

/// `remoru host install-user-step`（隠し）：実行者の権限で準備し、結果を JSON 1 行で標準出力へ返す。
/// root で呼ばれたら何もしない（root が実行者のパスを作る事故を防ぐ。docs/design/03_architecture.md「導入」）。
async fn run_install_user_step(
    data_dir: &Path,
    repos_root: &Path,
    service_running: bool,
) -> ExitCode {
    if nix::unistd::geteuid().is_root() {
        eprintln!("install-user-step は root では実行できません");
        return ExitCode::FAILURE;
    }
    match install::user_step::run(data_dir, repos_root, service_running).await {
        Ok(output) => match serde_json::to_string(&output) {
            Ok(line) => {
                println!("{line}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("結果を出力できません: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

/// `remoru host serve`：Web の配信と WebSocket の待ち受けを始める。
async fn run_serve() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let port = port_from_env()?;
    let data_dir = data_dir_from_env()?;

    // トークンが無ければ新規作成する。失効済み（空ファイル）なら再発行を促して止まる。
    match load_or_create_token(&data_dir) {
        Ok(_) => {}
        Err(GatewayError::InvalidTokenFile { .. }) => {
            tracing::error!(
                "トークンが失効済みです。`remoru host token --reissue` で再発行してから起動してください"
            );
            return Err(GatewayError::InvalidTokenFile {
                path: token_path(&data_dir),
            }
            .into());
        }
        Err(err) => return Err(err.into()),
    }

    // 認証は conn.hello ごとにトークンファイルを読み直すため、
    // 稼働中の token --reissue / --revoke が即座に効く（docs/design/03_architecture.md「CLI」）
    let db_path = data_dir.join(DB_FILE_NAME);
    let store = StoreHandle::open(&db_path).await?;
    let _admin = admin_start(&data_dir, store.clone()).await?;
    match gitops::GitOps::new(store.clone())
        .recover_interrupted_clones()
        .await
    {
        Ok(0) => {}
        Ok(count) => {
            tracing::warn!(
                count,
                "前回起動時に中断された clone を failed に復旧しました"
            );
        }
        Err(err) => {
            tracing::error!(error = %err, "中断された clone の起動時復旧に失敗しました");
        }
    }
    tokio::spawn(prune_journal_periodically(
        store.clone(),
        JOURNAL_PRUNE_INTERVAL,
    ));
    let (state, dispatcher, inbound_rx) = build_serve_runtime(
        store,
        Arc::new(TokenFileSource::new(data_dir.clone())),
        GatewayConfig::default(),
    );
    tokio::spawn(dispatcher.run(inbound_rx));

    if <WebAssets as RustEmbed>::get(INDEX_PATH).is_none() {
        tracing::warn!(
            "web/dist に index.html がありません。`cd web && npm run build` 後にビルドし直してください"
        );
    }

    let listeners = bind_listeners(port).await?;
    let addrs: Vec<String> = listeners
        .iter()
        .filter_map(|l| l.local_addr().ok().map(|a| a.to_string()))
        .collect();
    tracing::info!(
        addr = %addrs.join(", "),
        data_dir = %data_dir.display(),
        "待ち受けを開始しました"
    );
    let web: SharedWebSource = Arc::new(WebAssets);
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = serve(listeners, state, web) => result?,
        result = tokio::signal::ctrl_c() => result?,
        _ = term.recv() => {},
    }
    Ok(())
}

/// 7 日保持のジャーナルを起動直後と以降 1 時間ごとに掃除する。
const JOURNAL_PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);

async fn prune_journal_periodically(store: StoreHandle, period: Duration) {
    let mut interval = tokio::time::interval(period);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0);
        if let Err(err) = store.prune_journal(now).await {
            tracing::error!(error = %err, "ジャーナルの定期掃除に失敗しました");
        }
    }
}

/// `remoru host token`：どれも指定が無ければ `--show` とみなす。
fn run_token(show: bool, reissue: bool, revoke: bool, link: bool) -> ExitCode {
    let data_dir = match data_dir_from_env() {
        Ok(dir) => dir,
        Err(err) => {
            tracing::error!(error = %err, "データディレクトリを決定できませんでした");
            return ExitCode::FAILURE;
        }
    };

    let show = show || !(show || reissue || revoke || link);
    let result = if show {
        token_show(&data_dir)
    } else if reissue {
        token_reissue(&data_dir)
    } else if revoke {
        token_revoke(&data_dir)
    } else {
        token_link(&data_dir)
    };

    match result {
        // false は「失効済みを利用者が知った」（すでに stderr へ案内済み）
        Ok(handled) if handled => ExitCode::SUCCESS,
        Ok(_) => ExitCode::FAILURE,
        Err(err) => {
            tracing::error!(error = %err, "トークンの操作に失敗しました");
            ExitCode::FAILURE
        }
    }
}

/// `--show`：トークンを stdout に出す。失効済みなら案内して `false` を返す。
fn token_show(data_dir: &Path) -> Result<bool> {
    let Some(token) = load_token_for_cli(data_dir)? else {
        return Ok(false);
    };
    println!("{}", token.as_str());
    Ok(true)
}

/// `--reissue`：新しいトークンを発行して置き換え、stdout に出す。
fn token_reissue(data_dir: &Path) -> Result<bool> {
    let token = PairingToken::generate()?;
    replace_token(data_dir, &token)?;
    println!("{}", token.as_str());
    eprintln!("新しいトークンを発行しました。以前のトークンはもう使えません。");
    Ok(true)
}

/// `--revoke`：トークンを空にして以降の接続をすべて拒否する。
fn token_revoke(data_dir: &Path) -> Result<bool> {
    revoke_token(data_dir)?;
    eprintln!(
        "トークンを失効させました。以降の接続はすべて拒否されます。復帰は `remoru host token --reissue` です。"
    );
    Ok(true)
}

/// `--link`：トークン付きの Web リンクを出す（docs/design/03_architecture.md「CLI」）。
fn token_link(data_dir: &Path) -> Result<bool> {
    let Some(token) = load_token_for_cli(data_dir)? else {
        return Ok(false);
    };
    let port = port_from_env()?;
    let origin = tailscale_web_origin().unwrap_or_else(|| gateway::link::local_origin(port));
    println!("{}", gateway::link::token_link(&origin, token.as_str()));
    eprintln!("このリンクにはトークンが含まれます。人に送らないでください。");
    Ok(true)
}

/// トークンを読む。失効済みなら stderr へ案内して `None` を返す。
fn load_token_for_cli(data_dir: &Path) -> Result<Option<PairingToken>> {
    match load_or_create_token(data_dir) {
        Ok(token) => Ok(Some(token)),
        Err(GatewayError::InvalidTokenFile { .. }) => {
            eprintln!(
                "トークンは失効済みです。`remoru host token --reissue` で再発行してください。"
            );
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

/// `tailscale status --json` から自分の DNS 名（`<マシン名>.<tailnet>.ts.net`）を得る。
///
/// tailscale が無い・止まっているときは `None`（リンクは `http://127.0.0.1:<port>` に戻る）。
fn tailscale_web_origin() -> Option<String> {
    let output = std::process::Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    gateway::link::web_origin_from_status_json(&output.stdout)
}

/// `run_serve()` のゲートウェイとディスパッチャを組み立てる。
fn build_serve_runtime(
    store: StoreHandle,
    token_source: Arc<dyn gateway::token::PairingTokenSource>,
    config: GatewayConfig,
) -> (
    GatewayState,
    session::Dispatcher,
    tokio::sync::mpsc::Receiver<remoru_protocol::Envelope>,
) {
    let host_info = session::build_runtime_host_info();
    let (state, inbound_rx) = GatewayState::with_token_source(
        store.clone(),
        token_source,
        config,
        Arc::clone(&host_info) as Arc<dyn HostInfoProvider>,
    );
    let dispatcher = session::build_dispatcher_with_host_info(store, state.sender(), &host_info);
    (state, dispatcher, inbound_rx)
}

// docs/design/03_architecture.md「CLI」。ソケットの寿命を serve に合わせる。
struct AdminSocket {
    path: std::path::PathBuf,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for AdminSocket {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 保守処理（dump・verify・export）の同時実行数。2 件目は待たせず、すぐ「実行中」で断る
/// （待たせると接続と読み取りトランザクションがたまるため）。
const ADMIN_BUSY_MESSAGE: &str = "別の保守処理を実行中です。終わってからやり直してください";

/// admin.sock の接続・入力の上限。
#[derive(Clone, Copy)]
struct AdminLimits {
    /// 同時に開ける接続数。超えた接続はすぐ閉じる
    max_connections: usize,
    /// コマンド行の最大バイト数（改行を除く）
    line_bytes: usize,
    /// コマンド行を受け取るまでの期限
    read_timeout: Duration,
}

impl Default for AdminLimits {
    fn default() -> Self {
        Self {
            max_connections: 4,
            line_bytes: 256,
            read_timeout: Duration::from_secs(5),
        }
    }
}

async fn admin_start(dir: &Path, store: StoreHandle) -> std::io::Result<AdminSocket> {
    admin_start_with(dir, store, AdminLimits::default()).await
}

async fn admin_start_with(
    dir: &Path,
    store: StoreHandle,
    limits: AdminLimits,
) -> std::io::Result<AdminSocket> {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
    let path = dir.join("admin.sock");
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = tokio::net::UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    let slots = Arc::new(tokio::sync::Semaphore::new(1));
    let connections = Arc::new(tokio::sync::Semaphore::new(limits.max_connections));
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            // 受け付けた時点で数える。多すぎる接続は何も読まずに閉じる。
            let Ok(connection) = Arc::clone(&connections).try_acquire_owned() else {
                continue;
            };
            let store = store.clone();
            let slots = Arc::clone(&slots);
            tokio::spawn(async move {
                let _connection = connection;
                let (read, mut write) = stream.into_split();
                let mut line = Vec::new();
                let mut reader = BufReader::new(read.take(limits.line_bytes as u64 + 1));
                let read_line = reader.read_until(b'\n', &mut line);
                match tokio::time::timeout(limits.read_timeout, read_line).await {
                    Ok(Ok(_)) => {}
                    _ => return,
                }
                if line.len() > limits.line_bytes {
                    let long = store::Frame::Error {
                        message: "コマンドが長すぎます".into(),
                    };
                    let _ = write_frame(&mut write, &long).await;
                    return;
                }
                let Ok(permit) = slots.try_acquire_owned() else {
                    let busy = store::Frame::Error {
                        message: ADMIN_BUSY_MESSAGE.into(),
                    };
                    let _ = write_frame(&mut write, &busy).await;
                    return;
                };
                let command = String::from_utf8_lossy(&line).trim().to_string();
                let mut frames = store.maintenance_stream(command);
                let mut permit = Some(permit);
                while let Some(frame) = frames.recv().await {
                    // クライアントは Done を受けたら次のコマンドを送ってよいので、
                    // Done を書く前に枠を返す（後で返すと次の接続が「実行中」で断られる）
                    if matches!(frame, store::Frame::Done) {
                        drop(permit.take());
                    }
                    // 書けなければ rx を捨てて、読み取り側も止める。
                    if write_frame(&mut write, &frame).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    Ok(AdminSocket { path, task })
}

async fn write_frame(
    write: &mut tokio::net::unix::OwnedWriteHalf,
    frame: &store::Frame,
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    let mut bytes = serde_json::to_vec(frame)?;
    bytes.push(b'\n');
    write.write_all(&bytes).await
}

async fn run_maintenance(command: &str, out: Option<std::path::PathBuf>) -> ExitCode {
    match maintenance_command(command, out).await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn maintenance_command(
    command: &str,
    out: Option<std::path::PathBuf>,
) -> std::result::Result<bool, Box<dyn std::error::Error>> {
    let dir = data_dir_from_env()?;
    maintenance_command_in_dir(&dir, command, out).await
}

/// dump の出力先。同じディレクトリの一時ファイルに書き、成功してから置き換える
/// （失敗しても既存の出力先は壊れない）。
struct DumpTarget {
    tmp: std::path::PathBuf,
    dest: std::path::PathBuf,
}

fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

impl DumpTarget {
    /// DB 自体（リンク・ハードリンクを含む）を出力先にしようとしたら拒否する。
    fn create(dest: &Path, db: &Path) -> std::io::Result<(Self, std::fs::File)> {
        if let (Ok(d), Ok(b)) = (std::fs::metadata(dest), std::fs::metadata(db))
            && same_file(&d, &b)
        {
            return Err(std::io::Error::other(
                "出力先がデータベース自身です。別のファイルを指定してください",
            ));
        }
        dest.file_name()
            .ok_or_else(|| std::io::Error::other("出力先が不正です"))?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = dest.with_file_name(format!(".remoru-tmp.{}.{nanos}", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        Ok((
            Self {
                tmp,
                dest: dest.to_path_buf(),
            },
            file,
        ))
    }

    fn commit(self) -> std::io::Result<()> {
        std::fs::rename(&self.tmp, &self.dest)
    }

    fn discard(self) {
        let _ = std::fs::remove_file(&self.tmp);
    }
}

async fn maintenance_command_in_dir(
    dir: &Path,
    command: &str,
    out: Option<std::path::PathBuf>,
) -> std::result::Result<bool, Box<dyn std::error::Error>> {
    use std::io::Write;
    // dump の出力先ファイルか標準出力（verify の問題一覧も標準出力）。export の出力先はディレクトリ。
    let mut target = None;
    let mut writer: Box<dyn Write> = match (command, &out) {
        ("dump", Some(path)) => {
            let (t, file) = DumpTarget::create(path, &dir.join(DB_FILE_NAME))?;
            target = Some(t);
            Box::new(std::io::BufWriter::new(file))
        }
        _ => Box::new(std::io::stdout().lock()),
    };
    let export_dir = match (command, out) {
        ("export", out) => Some(out.unwrap_or_else(|| "remoru-export".into())),
        _ => None,
    };
    let result = maintenance_run(dir, command, export_dir, &mut *writer).await;
    let flushed = writer.flush();
    drop(writer);
    match (result, flushed, target) {
        (Ok(clean), Ok(()), Some(t)) => {
            t.commit()?;
            Ok(clean)
        }
        (Ok(clean), Ok(()), None) => Ok(clean),
        (Ok(_), Err(e), t) => {
            if let Some(t) = t {
                t.discard();
            }
            Err(e.into())
        }
        (Err(e), _, t) => {
            if let Some(t) = t {
                t.discard();
            }
            Err(e)
        }
    }
}

/// 受け取ったフレームを、届いた順に出力先へ書く。全件をためない。
struct MaintenanceOutput<'a> {
    writer: &'a mut dyn std::io::Write,
    export_dir: Option<std::path::PathBuf>,
    export_root: Option<export_fs::ExportRoot>,
    export_file: Option<export_fs::ExportFile>,
    problems: usize,
    done: bool,
}

impl MaintenanceOutput<'_> {
    fn apply(&mut self, frame: store::Frame) -> std::io::Result<()> {
        match frame {
            store::Frame::Dump { line } => self.writer.write_all(line.as_bytes()),
            store::Frame::FileStart { path } => {
                if self.export_root.is_none() {
                    let dir = self.export_dir.as_deref().ok_or_else(|| {
                        std::io::Error::other("export 以外でファイルが届きました")
                    })?;
                    self.export_root = Some(export_fs::ExportRoot::open(dir)?);
                }
                if let Some(root) = &self.export_root {
                    self.export_file = Some(root.create(Path::new(&path))?);
                }
                Ok(())
            }
            store::Frame::FileData { data } => match self.export_file.as_mut() {
                Some(file) => file.write_all(data.as_bytes()),
                None => Err(std::io::Error::other("ファイルの開始前に本文が届きました")),
            },
            store::Frame::FileEnd => match self.export_file.take() {
                Some(file) => file.commit(),
                None => Ok(()),
            },
            store::Frame::Problem { message } => {
                self.problems += 1;
                writeln!(self.writer, "{message}")
            }
            store::Frame::Error { message } => Err(std::io::Error::other(message)),
            store::Frame::Done => {
                self.done = true;
                Ok(())
            }
        }
    }
}

/// 戻り値は「問題なし」か（verify 以外は常に true）。
async fn maintenance_run(
    dir: &Path,
    command: &str,
    export_dir: Option<std::path::PathBuf>,
    writer: &mut dyn std::io::Write,
) -> std::result::Result<bool, Box<dyn std::error::Error>> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    if !matches!(command, "dump" | "export" | "verify") {
        return Err("不明なコマンドです".into());
    }
    let mut output = MaintenanceOutput {
        writer,
        export_dir,
        export_root: None,
        export_file: None,
        problems: 0,
        done: false,
    };
    let direct = store::maintenance_direct(&dir.join(DB_FILE_NAME), command, &mut |frame| {
        output
            .apply(frame)
            .map_err(|e| store::error::StoreError::Output(e.to_string()))
    });
    match direct {
        Ok(()) => {}
        Err(store::error::StoreError::Database(redb::DatabaseError::DatabaseAlreadyOpen)) => {
            // 稼働中の serve に頼む。応答は 1 行 1 フレームで届く。
            let mut socket = tokio::net::UnixStream::connect(dir.join("admin.sock")).await?;
            socket.write_all(format!("{command}\n").as_bytes()).await?;
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            while !output.done {
                line.clear();
                if reader.read_line(&mut line).await? == 0 {
                    return Err("ホストからの応答が途中で切れました".into());
                }
                output.apply(serde_json::from_str(&line)?)?;
            }
        }
        Err(e) => return Err(e.into()),
    }
    Ok(output.problems == 0)
}

#[cfg(test)]
mod cli_tests {
    use clap::Parser;

    use super::{Cli, HostCmd, Top};

    #[test]
    fn install_flags_are_parsed() {
        let cli = Cli::try_parse_from([
            "remoru",
            "host",
            "install",
            "--port",
            "5000",
            "--data-dir",
            "/d",
            "--repos-root",
            "/r",
            "--no-serve",
            "--no-wsl-task",
        ])
        .unwrap();
        let Top::Host {
            command:
                HostCmd::Install {
                    port,
                    data_dir,
                    repos_root,
                    no_serve,
                    no_wsl_task,
                },
        } = cli.command
        else {
            panic!("install ではない");
        };
        assert_eq!(port, Some(5000));
        assert_eq!(data_dir.as_deref(), Some(std::path::Path::new("/d")));
        assert_eq!(repos_root.as_deref(), Some(std::path::Path::new("/r")));
        assert!(no_serve && no_wsl_task);
    }

    #[test]
    fn install_user_step_is_hidden_but_parses() {
        use clap::CommandFactory;
        let cli = Cli::try_parse_from([
            "remoru",
            "host",
            "install-user-step",
            "--data-dir",
            "/d",
            "--repos-root",
            "/r",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Top::Host {
                command: HostCmd::InstallUserStep { .. }
            }
        ));
        let mut cmd = Cli::command();
        let host = cmd.find_subcommand_mut("host").unwrap();
        let step = host.find_subcommand("install-user-step").unwrap();
        assert!(step.is_hide_set(), "ヘルプに出さない");
    }

    #[test]
    fn no_serve_help_says_only_tailscale_serve_is_skipped() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let host = cmd.find_subcommand_mut("host").unwrap();
        let install = host.find_subcommand("install").unwrap();
        let arg = install
            .get_arguments()
            .find(|a| a.get_id() == "no_serve")
            .unwrap();
        let help = arg.get_help().unwrap().to_string();
        assert!(help.contains("tailscale serve"));
        assert!(help.contains("サービスは起動する"), "{help}");
        assert!(!help.contains("サービスの起動と"), "{help}");
    }

    #[test]
    fn install_defaults_to_no_flags() {
        let cli = Cli::try_parse_from(["remoru", "host", "install"]).unwrap();
        assert!(matches!(
            cli.command,
            Top::Host {
                command: HostCmd::Install {
                    port: None,
                    data_dir: None,
                    repos_root: None,
                    no_serve: false,
                    no_wsl_task: false
                }
            }
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::time::Duration;

    use futures_util::{SinkExt, StreamExt};
    use remoru_protocol::chat::{
        ShellAbort, ShellExec, ShellExecResponse, ShellExit, ShellExitStatus,
    };
    use remoru_protocol::conn::{ActiveRun, ClientOs, ConnHello, ConnWelcome, HostStatus, RunKind};
    use remoru_protocol::repo::RepoStatus;
    use remoru_protocol::{Envelope, HarnessKind, PROTOCOL_VERSION};
    use tempfile::TempDir;
    use tokio::net::TcpListener;
    use tokio::time::timeout;
    use tokio_tungstenite::tungstenite::Message as ClientMessage;

    use crate::gateway::config::{GatewayConfig, WS_PATH};
    use crate::gateway::router;
    use crate::gateway::token::load_or_create_token;
    use crate::gateway::web::TestAssets;
    use crate::id::new_ulid;
    use crate::store::handle::StoreHandle;
    use crate::store::model::RepoRecord;

    use super::build_serve_runtime;

    type WsClient = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn recv_envelope(ws: &mut WsClient, wait: Duration) -> Envelope {
        let frame = timeout(wait, ws.next())
            .await
            .expect("WebSocket 受信がタイムアウトしました")
            .expect("WebSocket ストリームが閉じました")
            .expect("WebSocket 受信エラー");
        match frame {
            ClientMessage::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("想定外のフレーム: {other:?}"),
        }
    }

    async fn send_envelope(ws: &mut WsClient, env: &Envelope) {
        ws.send(ClientMessage::Text(
            serde_json::to_string(env).unwrap().into(),
        ))
        .await
        .unwrap();
    }

    async fn connect_and_hello(
        url: &str,
        token: &str,
        hello_id: &str,
    ) -> (WsClient, ConnWelcome, HostStatus) {
        let (mut ws, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let hello = Envelope {
            v: PROTOCOL_VERSION,
            id: hello_id.to_string(),
            kind: "conn.hello".to_string(),
            r#ref: None,
            seq: None,
            data: serde_json::to_value(ConnHello {
                token: token.to_string(),
                client_version: "0.1.0".to_string(),
                client_os: ClientOs::Web,
                user_agent: None,
            })
            .unwrap(),
            error: None,
        };
        send_envelope(&mut ws, &hello).await;

        let welcome_env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(welcome_env.kind, "conn.welcome");
        let welcome: ConnWelcome = serde_json::from_value(welcome_env.data).unwrap();

        let status_env = recv_envelope(&mut ws, Duration::from_secs(5)).await;
        assert_eq!(status_env.kind, "host.status");
        let status: HostStatus = serde_json::from_value(status_env.data).unwrap();

        (ws, welcome, status)
    }

    #[tokio::test]
    async fn journal_cleanup_runs_on_start_and_periodically() {
        use crate::store::model::JournalResync;
        let dir = TempDir::new().unwrap();
        let store = StoreHandle::open(&dir.path().join("cleanup.redb"))
            .await
            .unwrap();
        store
            .append_journal("test".into(), serde_json::Value::Null, 0)
            .await
            .unwrap();
        let task = tokio::spawn(super::prune_journal_periodically(
            store.clone(),
            Duration::from_millis(50),
        ));
        timeout(Duration::from_secs(5), async {
            loop {
                if matches!(
                    store.resync_journal(0).await.unwrap(),
                    JournalResync::SeqTooOld { .. }
                ) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("起動時の掃除が実行されませんでした");
        store
            .append_journal("test".into(), serde_json::Value::Null, 0)
            .await
            .unwrap();
        timeout(Duration::from_secs(5), async {
            loop {
                if matches!(
                    store.resync_journal(1).await.unwrap(),
                    JournalResync::SeqTooOld { .. }
                ) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("定期掃除が実行されませんでした");
        task.abort();
    }

    #[tokio::test]
    async fn silent_running_shell_appears_in_active_runs_on_reconnect_welcome_and_host_status() {
        let root = TempDir::new().unwrap();
        let data_dir = root.path().join("data");
        let worktree_dir = root.path().join("wt-main");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&worktree_dir).unwrap();

        let db_path = data_dir.join("remoru.redb");
        let store = StoreHandle::open(&db_path).await.unwrap();
        let token = load_or_create_token(&data_dir).unwrap();

        let repo_id = new_ulid();
        let session_id = new_ulid();
        store
            .put_repo(
                repo_id.clone(),
                RepoRecord {
                    name: "demo".to_string(),
                    remote_url: "https://example.com/demo.git".to_string(),
                    path: worktree_dir.to_string_lossy().to_string(),
                    default_harness: HarnessKind::Pi,
                    clone_state: RepoStatus::Ready,
                    created_at: 1,
                },
            )
            .await
            .unwrap();
        store
            .create_worktree_with_session(
                repo_id,
                "main".to_string(),
                session_id.clone(),
                worktree_dir.to_string_lossy().to_string(),
                1,
            )
            .await
            .unwrap();

        let (state, dispatcher, inbound_rx) =
            build_serve_runtime(store, Arc::new(token.clone()), GatewayConfig::default());
        let dispatcher_handle = tokio::spawn(dispatcher.run(inbound_rx));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(state, Arc::new(TestAssets));
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let url = format!("ws://{addr}{WS_PATH}");
        let (mut ws1, welcome1, status1) =
            connect_and_hello(&url, token.as_str(), "c-000001").await;
        assert!(welcome1.active_runs.is_empty());
        assert_eq!(status1.active_runs, 0);

        // 無出力のコマンドを起動する（shell.chunk が出ない状態で実行中になる）
        let exec_req = Envelope {
            v: PROTOCOL_VERSION,
            id: "c-000002".to_string(),
            kind: "shell.exec".to_string(),
            r#ref: None,
            seq: None,
            data: serde_json::to_value(ShellExec {
                session_id: session_id.clone(),
                command: "sleep 30".to_string(),
            })
            .unwrap(),
            error: None,
        };
        send_envelope(&mut ws1, &exec_req).await;

        let exec_res: ShellExecResponse = loop {
            let env = recv_envelope(&mut ws1, Duration::from_secs(5)).await;
            if env.r#ref.as_deref() == Some("c-000002") {
                assert!(env.error.is_none(), "shell.exec が失敗: {:?}", env.error);
                break serde_json::from_value(env.data).unwrap();
            }
        };

        // 実行中に切断して再接続する
        let _ = ws1.close(None).await;

        let (mut ws2, welcome2, status2) =
            connect_and_hello(&url, token.as_str(), "c-000010").await;
        assert_eq!(
            welcome2.active_runs,
            vec![ActiveRun {
                run_id: exec_res.run_id.clone(),
                session_id: session_id.clone(),
                kind: RunKind::Shell,
            }],
            "実行中の無出力シェルが conn.welcome.activeRuns に載ること"
        );
        assert_eq!(
            status2.active_runs, 1,
            "実行中の無出力シェルが host.status.activeRuns に載ること"
        );

        // 後片付け: 中断して 0 件へ戻ることも確認
        let abort_req = Envelope {
            v: PROTOCOL_VERSION,
            id: "c-000011".to_string(),
            kind: "shell.abort".to_string(),
            r#ref: None,
            seq: None,
            data: serde_json::to_value(ShellAbort {
                run_id: exec_res.run_id.clone(),
            })
            .unwrap(),
            error: None,
        };
        send_envelope(&mut ws2, &abort_req).await;

        let mut saw_exit = false;
        let mut saw_zero_status = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !(saw_exit && saw_zero_status) {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(
                !rem.is_zero(),
                "abort 後の終了イベントまたは host.status(0) が届きません"
            );
            let env = recv_envelope(&mut ws2, rem).await;
            if env.kind == "shell.exit" {
                let exit: ShellExit = serde_json::from_value(env.data).unwrap();
                assert_eq!(exit.run_id, exec_res.run_id);
                assert_eq!(exit.status, ShellExitStatus::Aborted);
                saw_exit = true;
            } else if env.kind == "host.status" {
                let st: HostStatus = serde_json::from_value(env.data).unwrap();
                if st.active_runs == 0 {
                    saw_zero_status = true;
                }
            }
        }

        server_handle.abort();
        dispatcher_handle.abort();
    }
}

#[cfg(test)]
mod admin_socket_roundtrip_tests {
    /// 前の処理の Done を受けた直後に次を送っても「別の保守処理を実行中」で断られない。
    #[tokio::test]
    async fn back_to_back_commands_are_not_refused_as_busy() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::StoreHandle::open(dir.path().join(super::DB_FILE_NAME))
            .await
            .unwrap();
        let socket = super::admin_start(dir.path(), store).await.unwrap();
        for i in 0..500 {
            let result = super::maintenance_command_in_dir(dir.path(), "verify", None).await;
            assert!(
                matches!(result, Ok(true)),
                "{i} 回目で失敗: {:?}",
                result.map_err(|e| e.to_string())
            );
        }
        drop(socket);
    }

    #[tokio::test]
    async fn dump_verify_export_through_socket() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::StoreHandle::open(dir.path().join(super::DB_FILE_NAME))
            .await
            .unwrap();
        store
            .put_repo(
                "r".into(),
                super::store::model::RepoRecord {
                    name: "repo".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        store
            .put_session(
                "r".into(),
                "s".into(),
                super::store::model::SessionRecord {
                    branch: "main".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let socket = super::admin_start(dir.path(), store).await.unwrap();
        let dump = dir.path().join("dump.jsonl");
        assert!(
            super::maintenance_command_in_dir(dir.path(), "dump", Some(dump.clone()))
                .await
                .unwrap()
        );
        assert!(std::fs::read_to_string(dump).unwrap().contains("repo/r"));
        assert!(
            super::maintenance_command_in_dir(dir.path(), "verify", None)
                .await
                .unwrap()
        );
        let export = dir.path().join("export");
        assert!(
            super::maintenance_command_in_dir(dir.path(), "export", Some(export.clone()))
                .await
                .unwrap()
        );
        assert!(
            std::fs::read_to_string(export.join("repo/main.md"))
                .unwrap()
                .contains("repo / main")
        );
        drop(socket);
        assert!(!dir.path().join("admin.sock").exists());
    }
}

#[cfg(test)]
mod export_symlink_regression {
    #[tokio::test]
    async fn rejects_symlinked_export_directory_and_file() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let db = dir.path().join(super::DB_FILE_NAME);
        let db = redb::Database::create(db).unwrap();
        let tx = db.begin_write().unwrap();
        {
            let mut t = tx
                .open_table(redb::TableDefinition::<&[u8], &[u8]>::new("kv"))
                .unwrap();
            t.insert(b"repo/r".as_slice(), br#"{"name":"repo"}"#.as_slice())
                .unwrap();
            t.insert(b"sess/r/s".as_slice(), br#"{"branch":"main"}"#.as_slice())
                .unwrap();
        }
        tx.commit().unwrap();
        drop(db);
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        let target = outside.path().join("main.md");
        std::fs::write(&target, "unchanged").unwrap();
        symlink(outside.path(), out.join("repo")).unwrap();
        assert!(
            super::maintenance_command_in_dir(dir.path(), "export", Some(out.clone()))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "unchanged");
        std::fs::remove_file(out.join("repo")).unwrap();
        std::fs::create_dir(out.join("repo")).unwrap();
        symlink(&target, out.join("repo/main.md")).unwrap();
        // 最後のファイルがリンクでも、リンク先は触らず、リンク自体が置き換わる。
        assert!(
            super::maintenance_command_in_dir(dir.path(), "export", Some(out.clone()))
                .await
                .unwrap()
        );
        assert_eq!(std::fs::read_to_string(target).unwrap(), "unchanged");
        assert!(
            !std::fs::symlink_metadata(out.join("repo/main.md"))
                .unwrap()
                .is_symlink()
        );
    }
}

#[cfg(test)]
mod admin_streaming_tests {
    use std::sync::{Arc, Mutex};

    /// 書き込みの回数と中身を記録する。
    #[derive(Clone, Default)]
    struct RecordingWriter(Arc<Mutex<Vec<Vec<u8>>>>);
    impl std::io::Write for RecordingWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().push(buf.to_vec());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    async fn store_with_big_repos(
        dir: &std::path::Path,
        count: usize,
        size: usize,
    ) -> super::StoreHandle {
        let store = super::StoreHandle::open(dir.join(super::DB_FILE_NAME))
            .await
            .unwrap();
        for i in 0..count {
            store
                .put_repo(
                    format!("r{i:04}"),
                    super::store::model::RepoRecord {
                        path: "x".repeat(size),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        store
    }

    #[tokio::test]
    async fn stream_is_bounded_by_the_receiver() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_big_repos(dir.path(), 60, 8).await;
        let mut rx = store.maintenance_stream("dump".into());
        let first = rx.recv().await.unwrap();
        assert!(matches!(first, super::store::Frame::Dump { .. }));
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        // 61 件以上ある行のうち、受け手が読まない分は生成されずにチャンネルで止まる。
        assert!(rx.len() <= 4, "queued {}", rx.len());
        let mut count = 1;
        while let Some(f) = rx.recv().await {
            match f {
                super::store::Frame::Dump { .. } => count += 1,
                super::store::Frame::Done => break,
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(count, 61); // 60 repo + schema_version
    }

    #[tokio::test]
    async fn cli_writes_dump_one_record_at_a_time_directly_and_via_socket() {
        let dir = tempfile::tempdir().unwrap();
        let store = store_with_big_repos(dir.path(), 5, 8).await;
        let socket = super::admin_start(dir.path(), store).await.unwrap();
        let writer = RecordingWriter::default();
        let mut w = writer.clone();
        assert!(
            super::maintenance_run(dir.path(), "dump", None, &mut w)
                .await
                .unwrap()
        );
        let writes = writer.0.lock().unwrap().clone();
        assert_eq!(writes.len(), 6, "1 件につき 1 回の書き込み");
        assert!(writes.iter().all(|w| w.ends_with(b"\n")));
        drop(socket);
    }

    #[tokio::test]
    async fn direct_dump_writes_per_record() {
        let dir = tempfile::tempdir().unwrap();
        drop(store_with_big_repos(dir.path(), 5, 8).await);
        // StoreHandle を落としても DB を閉じるまで待つ
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let writer = RecordingWriter::default();
        let mut w = writer.clone();
        assert!(
            super::maintenance_run(dir.path(), "dump", None, &mut w)
                .await
                .unwrap()
        );
        assert_eq!(writer.0.lock().unwrap().len(), 6);
    }

    #[tokio::test]
    async fn second_admin_request_is_refused_while_one_is_running() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        // 受け手が読まないと止まるだけの量（ソケットの送信バッファより十分大きい）
        let store = store_with_big_repos(dir.path(), 200, 64 * 1024).await;
        let _socket = super::admin_start(dir.path(), store).await.unwrap();
        let path = dir.path().join("admin.sock");
        let mut first = tokio::net::UnixStream::connect(&path).await.unwrap();
        first.write_all(b"dump\n").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let mut second = tokio::net::UnixStream::connect(&path).await.unwrap();
        second.write_all(b"verify\n").await.unwrap();
        let mut line = String::new();
        BufReader::new(second).read_line(&mut line).await.unwrap();
        assert!(line.contains("実行中"), "{line}");
        // 1 件目を読み切ると、次は受け付けられる。
        let mut reader = BufReader::new(first);
        let mut n = 0;
        loop {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 || line.contains("\"done\"") {
                break;
            }
            n += 1;
        }
        assert!(n > 100);
        drop(reader);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let mut third = tokio::net::UnixStream::connect(&path).await.unwrap();
        third.write_all(b"verify\n").await.unwrap();
        line.clear();
        BufReader::new(third).read_line(&mut line).await.unwrap();
        assert!(!line.contains("実行中"), "{line}");
    }
}

#[cfg(test)]
mod review_b_tests {
    use std::os::unix::fs::symlink;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn seeded(dir: &std::path::Path) {
        let store = super::StoreHandle::open(dir.join(super::DB_FILE_NAME))
            .await
            .unwrap();
        store
            .put_repo("r".into(), Default::default())
            .await
            .unwrap();
        drop(store);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    #[tokio::test]
    async fn dump_out_refuses_the_db_itself_and_its_links() {
        let dir = tempfile::tempdir().unwrap();
        seeded(dir.path()).await;
        let db = dir.path().join(super::DB_FILE_NAME);
        let before = std::fs::read(&db).unwrap();
        let soft = dir.path().join("soft");
        symlink(&db, &soft).unwrap();
        let hard = dir.path().join("hard");
        std::fs::hard_link(&db, &hard).unwrap();
        for target in [db.clone(), soft, hard] {
            assert!(
                super::maintenance_command_in_dir(dir.path(), "dump", Some(target))
                    .await
                    .is_err()
            );
            assert_eq!(std::fs::read(&db).unwrap(), before);
        }
        // 普通の出力先は成功し、一時ファイルが残らない。
        let out = dir.path().join("out.jsonl");
        assert!(
            super::maintenance_command_in_dir(dir.path(), "dump", Some(out.clone()))
                .await
                .unwrap()
        );
        assert!(std::fs::read_to_string(&out).unwrap().contains("repo/r"));
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".remoru-tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[tokio::test]
    async fn failed_dump_keeps_the_existing_output() {
        let dir = tempfile::tempdir().unwrap();
        // DB が無い（開けない）ので失敗する。既存の出力先は消えない。
        let out = dir.path().join("keep.jsonl");
        std::fs::write(&out, "old").unwrap();
        let sub = dir.path().join("empty");
        std::fs::create_dir(&sub).unwrap();
        assert!(
            super::maintenance_command_in_dir(&sub, "dump", Some(out.clone()))
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(out).unwrap(), "old");
    }

    async fn read_to_end_within(
        s: &mut tokio::net::UnixStream,
        secs: u64,
    ) -> Result<Vec<u8>, &'static str> {
        let mut buf = Vec::new();
        match tokio::time::timeout(std::time::Duration::from_secs(secs), async {
            loop {
                let mut chunk = [0u8; 4096];
                match s.read(&mut chunk).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                }
            }
        })
        .await
        {
            Ok(()) => Ok(buf),
            Err(_) => Err("閉じられなかった"),
        }
    }

    #[tokio::test]
    async fn admin_closes_overlong_command_line() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::StoreHandle::open(dir.path().join(super::DB_FILE_NAME))
            .await
            .unwrap();
        let _socket = super::admin_start(dir.path(), store).await.unwrap();
        let mut c = tokio::net::UnixStream::connect(dir.path().join("admin.sock"))
            .await
            .unwrap();
        let _ = c.write_all(&vec![b'a'; 4096]).await;
        let reply = read_to_end_within(&mut c, 2).await.unwrap();
        assert!(String::from_utf8_lossy(&reply).contains("長すぎ"));
    }

    #[tokio::test]
    async fn admin_limits_open_connections() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::StoreHandle::open(dir.path().join(super::DB_FILE_NAME))
            .await
            .unwrap();
        let _socket = super::admin_start(dir.path(), store).await.unwrap();
        let path = dir.path().join("admin.sock");
        let mut idle = Vec::new();
        for _ in 0..4 {
            idle.push(tokio::net::UnixStream::connect(&path).await.unwrap());
        }
        let mut fifth = tokio::net::UnixStream::connect(&path).await.unwrap();
        read_to_end_within(&mut fifth, 2).await.unwrap();
    }

    #[tokio::test]
    async fn admin_drops_connection_that_never_finishes_the_line() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::StoreHandle::open(dir.path().join(super::DB_FILE_NAME))
            .await
            .unwrap();
        let _socket = super::admin_start_with(
            dir.path(),
            store,
            super::AdminLimits {
                read_timeout: std::time::Duration::from_millis(200),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut c = tokio::net::UnixStream::connect(dir.path().join("admin.sock"))
            .await
            .unwrap();
        c.write_all(b"dum").await.unwrap();
        read_to_end_within(&mut c, 2).await.unwrap();
    }

    #[tokio::test]
    async fn export_to_hardlink_of_db_leaves_db_intact() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::StoreHandle::open(dir.path().join(super::DB_FILE_NAME))
            .await
            .unwrap();
        store
            .put_repo("r".into(), Default::default())
            .await
            .unwrap();
        store
            .put_session("r".into(), "s".into(), Default::default())
            .await
            .unwrap();
        drop(store);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let db = dir.path().join(super::DB_FILE_NAME);
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        // export の出力先 repo/main.md を DB へのハードリンクにしておく
        std::fs::create_dir(out.join("_")).unwrap();
        std::fs::hard_link(&db, out.join("_/_.md")).unwrap();
        let _ = super::maintenance_command_in_dir(dir.path(), "export", Some(out.clone())).await;
        // redb は開くだけでファイルの大きさを変えることがあるので、DB として読めて中身が残るかで見る。
        let reopened = redb::Database::open(&db).unwrap();
        use redb::{ReadableDatabase as _, ReadableTable as _};
        let read = reopened.begin_read().unwrap();
        let table = read
            .open_table(redb::TableDefinition::<&[u8], &[u8]>::new("kv"))
            .unwrap();
        assert!(table.get(b"repo/r".as_slice()).unwrap().is_some());
        assert!(
            std::fs::read_to_string(out.join("_/_.md"))
                .unwrap()
                .contains("# ")
        );
    }

    #[tokio::test]
    async fn long_output_names_do_not_overflow_temp_file_names() {
        let dir = tempfile::tempdir().unwrap();
        let long = "b".repeat(200);
        let store = super::StoreHandle::open(dir.path().join(super::DB_FILE_NAME))
            .await
            .unwrap();
        store
            .put_repo("r".into(), Default::default())
            .await
            .unwrap();
        store
            .put_session(
                "r".into(),
                "s".into(),
                super::store::model::SessionRecord {
                    branch: long.clone(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        drop(store);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let out = dir.path().join("out");
        assert!(
            super::maintenance_command_in_dir(dir.path(), "export", Some(out.clone()))
                .await
                .unwrap()
        );
        assert!(out.join(format!("_/{long}.md")).exists());
        // dump の長い --out（255 バイト以内）でも一時ファイルが作れる。
        let dump = dir.path().join("d".repeat(254));
        assert!(
            super::maintenance_command_in_dir(dir.path(), "dump", Some(dump.clone()))
                .await
                .unwrap()
        );
        assert!(dump.exists());
    }
}
