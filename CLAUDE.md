# Remoru

自宅のホストで AI コーディング・シェル・git をまとめて動かし、exe / Web クライアントから Tailscale 経由で操作するツール。

## 設計

- 正は `docs/design/`（README → 01〜05）。実装が設計とずれたら、先に設計書を直す
- UI の見た目の正は `ui/mock/client.html`（モック）。`ui/mock/host.html` は使わない

## 構成

- `internal/protocol`：WebSocket のメッセージ型（Go。型の正）。tygo で `web/src/protocol.gen.ts` を生成する
- `cmd/remoru`・`internal/*`：Go のホスト（M7 で移植中。`docs/design/03_architecture.md`「コードの構成」）
- `crates/remoru-protocol`：Rust 版のメッセージ型。Go 側と同じに保つ。#84 で外す
- `crates/remoru-host`：Rust 版のホスト（`remoru host …`）。Go 版ができたら #84 で外す
- `crates/remoru-client`：exe（Slint）
- `web/`：Web クライアント（TypeScript ＋ Vite、UI フレームワークなし）
- `i18n/ja.json`・`i18n/en.json`：exe と Web で共有する文言辞書
- 依存は host・client・web → protocol の一方向だけ

## コマンド

```sh
go generate ./internal/protocol      # protocol.gen.ts を作り直す（型を変えたら必ず。生成物もコミットする）
gofmt -l . && go vet ./... && go test ./...
cargo fmt && cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
(cd web && npm ci && npm run build)  # ホストは web/dist を埋め込むので先に作る
node scripts/check-i18n.mjs          # ja / en のキーがそろっているか
cargo xwin build -p remoru-client --release --target x86_64-pc-windows-msvc  # Windows 向け exe を作る
```

## 決まり

- 画面の文言は辞書のキーで書く。キーを足すときは ja と en の両方に足す
- ハーネスは trait `Harness` を通して扱い、Pi / OpenCode / Claude Code ごとの違いを外に漏らさない
- AI の出力とファイルの内容は、Web では HTML ではなく文字列として描く
