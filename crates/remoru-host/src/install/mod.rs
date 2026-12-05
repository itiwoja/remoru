//! `remoru host install`（docs/design/03_architecture.md「導入」）。
//!
//! 外の世界（ファイル・環境変数・コマンド・ユーザー情報・DB）は [`system::System`] を通し、
//! テストでは偽物に差し替える。判定と手順の組み立ては副作用のない関数（env・plan・unit）で、
//! [`run::run`] がそれらを順に呼ぶ。

pub mod env;
pub mod plan;
pub mod run;
pub mod system;
pub mod unit;
pub mod user_step;

pub use run::{InstallOptions, run};
pub use system::RealSystem;

#[cfg(test)]
mod fake;
