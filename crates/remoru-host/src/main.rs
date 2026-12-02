//! remoru ホスト。設計は docs/design/03_architecture.md。

mod gateway;
mod gitops;
mod harness;
mod id;
mod session;
mod store;

use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use gateway::config::{DB_FILE_NAME, GatewayConfig, data_dir_from_env, port_from_env};
use gateway::error::{GatewayError, Result};
use gateway::token::{
    PairingToken, TokenFileSource, load_or_create_token, replace_token, revoke_token, token_path,
};
use gateway::web::{INDEX_PATH, SharedWebSource, WebAssets};
use gateway::{DefaultHostInfo, GatewayState, bind_listener, serve};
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
            command: HostCmd::Serve,
        } => {
            if let Err(err) = run_serve().await {
                tracing::error!(error = %err, "serve を起動できませんでした");
                return ExitCode::FAILURE;
            }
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
    let (state, inbound_rx) = GatewayState::with_token_source(
        store.clone(),
        Arc::new(TokenFileSource::new(data_dir.clone())),
        GatewayConfig::default(),
        Arc::new(DefaultHostInfo),
    );

    let dispatcher = session::build_dispatcher(store, state.sender());
    tokio::spawn(dispatcher.run(inbound_rx));

    if <WebAssets as RustEmbed>::get(INDEX_PATH).is_none() {
        tracing::warn!(
            "web/dist に index.html がありません。`cd web && npm run build` 後にビルドし直してください"
        );
    }

    let listener = bind_listener(port).await?;
    tracing::info!(
        addr = %listener.local_addr()?,
        data_dir = %data_dir.display(),
        "待ち受けを開始しました"
    );
    let web: SharedWebSource = Arc::new(WebAssets);
    serve(listener, state, web).await?;
    Ok(())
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
    let origin = tailscale_web_origin().unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
    println!("{origin}/#t={}", token.as_str());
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
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let name = value
        .get("Self")?
        .get("DNSName")?
        .as_str()?
        .trim_end_matches('.');
    if name.is_empty() {
        None
    } else {
        Some(format!("https://{name}"))
    }
}
