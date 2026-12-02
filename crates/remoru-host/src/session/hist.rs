//! `hist.*` メッセージのディスパッチャハンドラ。

#[path = "../hist.rs"]
pub mod core;

use async_trait::async_trait;
use remoru_protocol::hist::{HistLoad, HistMore};
use remoru_protocol::{Envelope, ErrorCode};

use crate::session::{DispatchContext, MessageHandler};
use crate::store::handle::StoreHandle;

use self::core::HistService;

/// `hist.load` / `hist.more` を処理するハンドラ。
pub struct HistHandler {
    service: HistService,
}

impl HistHandler {
    pub fn new(store: StoreHandle) -> Self {
        Self {
            service: HistService::new(store),
        }
    }

    async fn handle_load(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: HistLoad = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("hist.load のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        match self.service.load(payload).await {
            Ok(resp) => match serde_json::to_value(resp) {
                Ok(data) => ctx.reply_ok(req, data).await,
                Err(err) => {
                    ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                        .await;
                }
            },
            Err(err) => {
                ctx.reply_error(req, err.code(), err.to_string(), None)
                    .await;
            }
        }
    }

    async fn handle_more(&self, ctx: &DispatchContext, req: &Envelope) {
        let payload: HistMore = match serde_json::from_value(req.data.clone()) {
            Ok(v) => v,
            Err(err) => {
                ctx.reply_error(
                    req,
                    ErrorCode::InvalidParam,
                    format!("hist.more のパラメータが不正です: {err}"),
                    None,
                )
                .await;
                return;
            }
        };

        match self.service.more(payload).await {
            Ok(resp) => match serde_json::to_value(resp) {
                Ok(data) => ctx.reply_ok(req, data).await,
                Err(err) => {
                    ctx.reply_error(req, ErrorCode::Internal, err.to_string(), None)
                        .await;
                }
            },
            Err(err) => {
                ctx.reply_error(req, err.code(), err.to_string(), None)
                    .await;
            }
        }
    }
}

#[async_trait]
impl MessageHandler for HistHandler {
    async fn handle(&self, ctx: &DispatchContext, envelope: Envelope) {
        match envelope.kind.as_str() {
            "hist.load" => self.handle_load(ctx, &envelope).await,
            "hist.more" => self.handle_more(ctx, &envelope).await,
            other => {
                ctx.reply_error(
                    &envelope,
                    ErrorCode::InvalidParam,
                    format!("未対応のメッセージ種別です: {other}"),
                    None,
                )
                .await;
            }
        }
    }
}
