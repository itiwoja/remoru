//! Web クライアントの静的配信。
//!
//! 仕様は docs/design/05_api.md「HTTP（Web の配信）」:
//! - rust-embed で `web/dist` をホストのバイナリに埋め込む
//! - `GET /` は `index.html`（`no-cache`）、`GET /assets/*` は immutable、ほかのパスは 404
//! - 認証はしない。操作はすべて WebSocket の `conn.hello` のあと
//!
//! ヘッダ・キャッシュ・圧縮のテストは `web/dist` ではなく
//! `tests/fixtures/web` の固定アセット（[`TestAssets`]）で行う。
//! 実 `web/dist` の中身は Web 側の Issue と通し確認で担保する。

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

/// 埋め込む Web クライアントのビルド成果物（`web/dist`）。
///
/// debug ビルドでは実行時にフォルダから読み、release ビルドではバイナリに埋め込む。
/// フォルダには `npm run build` 前でもビルドが通るよう `.gitkeep` だけコミットしてある。
#[derive(RustEmbed)]
#[folder = "$CARGO_MANIFEST_DIR/../../web/dist"]
pub struct WebAssets;

/// ヘッダ・キャッシュ・圧縮のテスト用固定アセット（`tests/fixtures/web`）。
#[cfg(test)]
#[derive(RustEmbed)]
#[folder = "$CARGO_MANIFEST_DIR/tests/fixtures/web"]
pub struct TestAssets;

/// 静的ファイルの参照先。本番は [`WebAssets`]、テストは [`TestAssets`]。
pub trait WebSource: Send + Sync + 'static {
    /// `index.html`・`assets/<ファイル名>` の形式のパスで中身を引く。
    fn get(&self, path: &str) -> Option<Vec<u8>>;
}

impl WebSource for WebAssets {
    fn get(&self, path: &str) -> Option<Vec<u8>> {
        <Self as RustEmbed>::get(path).map(|file| file.data.into_owned())
    }
}

#[cfg(test)]
impl WebSource for TestAssets {
    fn get(&self, path: &str) -> Option<Vec<u8>> {
        <Self as RustEmbed>::get(path).map(|file| file.data.into_owned())
    }
}

/// [`router`](super::router) に渡すアセットの参照先。
pub type SharedWebSource = std::sync::Arc<dyn WebSource>;

/// `GET /` で返すファイル。
pub const INDEX_PATH: &str = "index.html";

/// `GET /assets/<ファイル>` の待ち受けパス（axum のキャプチャ構文）。
pub const ASSETS_ROUTE: &str = "/assets/{*path}";

/// `Content-Security-Policy`（docs/design/05_api.md「HTTP」）。
pub const CSP: &str = "default-src 'self'; connect-src 'self'; img-src 'self' data:";

const ASSETS_PREFIX: &str = "assets/";
const CACHE_INDEX: &str = "no-cache";
const CACHE_ASSET: &str = "public, max-age=31536000, immutable";

/// 拡張子から `Content-Type` を決める。判別できないものは汎用のバイナリ扱いにする。
fn content_type(path: &str) -> &'static str {
    let ext = path.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    match ext {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// 埋め込みアセットをレスポンスに組み立てる。対応するファイルが無ければ 404。
fn asset_response(web: &dyn WebSource, path: &str, cache_control: &'static str) -> Response {
    let Some(bytes) = web.get(path) else {
        return (StatusCode::NOT_FOUND).into_response();
    };
    let mut response = (StatusCode::OK, bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(path)),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    response
}

/// `GET /`：`index.html` を `no-cache` で返す。
pub(super) async fn index(State(web): State<SharedWebSource>) -> Response {
    asset_response(web.as_ref(), INDEX_PATH, CACHE_INDEX)
}

/// `GET /assets/{*path}`：ハッシュ付きのファイルを immutable で返す。
pub(super) async fn asset(
    State(web): State<SharedWebSource>,
    Path(path): Path<String>,
) -> Response {
    let path = format!("{ASSETS_PREFIX}{path}");
    asset_response(web.as_ref(), &path, CACHE_ASSET)
}

/// 登録されていないパスは 404 で返す。
pub(super) async fn not_found() -> StatusCode {
    StatusCode::NOT_FOUND
}
