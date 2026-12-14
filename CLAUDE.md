# Remoru

自宅のホストで AI コーディング・シェル・git をまとめて動かし、Web クライアントから Tailscale 経由で操作するツール（exe は後の版）。

## 設計

- 正は `docs/design/`（README → 01〜05）。実装が設計とずれたら、先に設計書を直す
- UI の見た目の正は `ui/mock/client.html`（モック）

## 構成

- `internal/protocol`：WebSocket のメッセージ型（Go。型の正）。tygo で `web/src/protocol.gen.ts` を生成する
- `host/`（`host/cmd/remoru`・`host/internal/*`）：Go のホスト（`docs/design/03_architecture.md`「コードの構成」）
- `web/`：Web クライアント（TypeScript ＋ Vite、UI フレームワークなし）。`web/src` は機能ごとのフォルダに分ける。ホストは `web/dist` を埋め込む
- `android/`：Android アプリ（Kotlin、ライブラリなし）。ホストの Web を WebView で開く殻だけ。文言は `i18n/*.json` の `android.*` からビルド時に作る
- `fonts/`：Web（と後の exe）が使う OFL のフォント（入手元は `fonts/README.md`）
- `i18n/ja.json`・`i18n/en.json`：Web（と後の exe）で共有する文言辞書
- 依存は host・web → protocol の一方向だけ。host と web は互いのソースを参照しない
- Rust 版（ホスト・exe `remoru-client`・protocol の crate）は `v0.1.0-rc.2` のタグに残している。exe を作るときはそこから持ってくる

## コマンド

```sh
go generate ./internal/protocol      # protocol.gen.ts を作り直す（型を変えたら必ず。生成物もコミットする）
gofmt -l . && go vet ./... && go test ./...
(cd web && npm ci && npm run build)  # ホストは web/dist を埋め込むので先に作る
(cd web && npm test)
node scripts/check-i18n.mjs          # ja / en のキーがそろっているか
(cd android && ./gradlew testDebugUnitTest lintDebug assembleRelease)  # JDK 17 以上と Android SDK（ANDROID_HOME）が要る
CGO_ENABLED=0 go build -o remoru ./host/cmd/remoru  # 配布と同じ静的なビルド
```

## 決まり

- 画面の文言は辞書のキーで書く。キーを足すときは ja と en の両方に足す
- ハーネスは Pi・Claude Code・Antigravity（OpenCode は載せない）。interface `Harness`（`host/internal/harness`）を通して扱い、ハーネスごとの違いを外に漏らさない
- AI の出力とファイルの内容は、Web では HTML ではなく文字列として描く。AI の本文の Markdown は `web/src/markdown` で要素を組み立てて描き（`innerHTML` は使わない）、Mermaid の図は `data:` の `<img>` にする
