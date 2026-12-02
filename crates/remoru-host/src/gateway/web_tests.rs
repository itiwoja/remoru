//! HTTP 配信（ヘッダ・キャッシュ・圧縮）のテスト。
//!
//! 実 `web/dist` ではなく `tests/fixtures/web` の固定アセット（[`TestAssets`]）で検証する。
//! 実 `web/dist` の中身は Web 側の Issue と通し確認（#26）で担保する。

use std::io::Read;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use tower::ServiceExt;

use super::config::GatewayConfig;
use super::token::PairingToken;
use super::web::TestAssets;
use super::*;
use crate::store::handle::StoreHandle;

/// テスト用のルーターを組み立てる。ストアは使い捨ての一時 DB。
async fn test_app() -> Router {
    let dir = tempfile::TempDir::new().unwrap();
    let store = StoreHandle::open(dir.path().join("remoru.redb"))
        .await
        .unwrap();
    let token = PairingToken::generate().unwrap();
    let (state, _inbound_rx) = GatewayState::new(
        store,
        token,
        GatewayConfig::default(),
        Arc::new(DefaultHostInfo),
    );
    router(state, Arc::new(TestAssets))
}

/// `app` に `uri` を GET する。`accept_encoding` が `Some` なら `Accept-Encoding` を付ける。
async fn get(app: Router, uri: &str, accept_encoding: Option<&str>) -> Response {
    let mut builder = Request::builder().uri(uri);
    if let Some(value) = accept_encoding {
        builder = builder.header(header::ACCEPT_ENCODING, value);
    }
    app.oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap()
}

/// fixture の生の内容を読む。
fn fixture_bytes(rel: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/web/{rel}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

/// 全レスポンスに付くはずのセキュリティヘッダを確認する。
fn assert_security_headers(response: &Response) {
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .unwrap(),
        "default-src 'self'; connect-src 'self'; img-src 'self' data:"
    );
    assert_eq!(
        response
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .unwrap(),
        "nosniff"
    );
    assert_eq!(
        response.headers().get(header::REFERRER_POLICY).unwrap(),
        "no-referrer"
    );
}

#[tokio::test]
async fn index_served_with_no_cache_and_security_headers() {
    let response = get(test_app().await, "/", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_security_headers(&response);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/html; charset=utf-8"
    );
    assert_eq!(
        response.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-cache"
    );
    // 圧縮を要求しなければそのままの内容が返る
    assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(body.as_ref(), fixture_bytes("index.html").as_slice());
}

#[tokio::test]
async fn asset_served_immutable_with_vary_header() {
    let response = get(test_app().await, "/assets/app-test0123.js", None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_security_headers(&response);
    assert_eq!(
        response.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/javascript; charset=utf-8"
    );
    assert_eq!(
        response.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );
    // 圧縮可否で内容が変わるため、キャッシュの判定に Accept-Encoding を含める
    let vary = response
        .headers()
        .get(header::VARY)
        .and_then(|value| value.to_str().ok())
        .expect("Vary ヘッダがありません");
    assert!(vary.eq_ignore_ascii_case("accept-encoding"));

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        body.as_ref(),
        fixture_bytes("assets/app-test0123.js").as_slice()
    );
}

#[tokio::test]
async fn unknown_path_returns_404_with_security_headers() {
    let response = get(test_app().await, "/missing", None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert_security_headers(&response);
    assert!(response.headers().get(header::CACHE_CONTROL).is_none());
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(body.is_empty());
}

#[tokio::test]
async fn asset_not_in_embed_returns_404() {
    let response = get(test_app().await, "/assets/missing-abc.js", None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    // トラバーサル風のパスも埋め込みに hit しないので 404
    let response = get(test_app().await, "/assets/..%2F..%2Ftoken", None).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn asset_compressed_brotli_when_accepted() {
    let response = get(
        test_app().await,
        "/assets/app-test0123.js",
        Some("gzip, deflate, br"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_ENCODING).unwrap(),
        "br"
    );

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let mut plain = Vec::new();
    brotli::Decompressor::new(body.as_ref(), 4096)
        .read_to_end(&mut plain)
        .unwrap();
    assert_eq!(plain, fixture_bytes("assets/app-test0123.js"));
}

#[tokio::test]
async fn asset_compressed_gzip_when_brotli_not_accepted() {
    let response = get(
        test_app().await,
        "/assets/app-test0123.js",
        Some("gzip, deflate"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(header::CONTENT_ENCODING).unwrap(),
        "gzip"
    );

    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let mut plain = Vec::new();
    flate2::read::GzDecoder::new(body.as_ref())
        .read_to_end(&mut plain)
        .unwrap();
    assert_eq!(plain, fixture_bytes("assets/app-test0123.js"));
}

#[tokio::test]
async fn asset_not_compressed_when_identity_only() {
    let response = get(
        test_app().await,
        "/assets/app-test0123.js",
        Some("identity"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get(header::CONTENT_ENCODING).is_none());
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        body.as_ref(),
        fixture_bytes("assets/app-test0123.js").as_slice()
    );
}
