//! remoru ホスト。設計は docs/design/03_architecture.md。

mod gateway;
mod harness;
mod store;

use clap::{Parser, Subcommand};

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
}

#[tokio::main]
async fn main() {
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
            tracing::info!(
                protocol = remoru_protocol::PROTOCOL_VERSION,
                "serve（未実装）"
            );
        }
    }
}
