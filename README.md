# Remoru

自宅のホストで AI コーディング・シェル・git をまとめて動かし、Web クライアントから Tailscale 経由で操作するツールです。

- **ホスト**：Linux または WSL2（systemd 有効）で常駐する単一の静的バイナリ `remoru`（Go 製）。リポジトリ・ワークツリー・AI・シェル・履歴をすべて持ちます
- **クライアント**：ホストが配信する Web 画面（TypeScript + Vite）。ブラウザで `https://<マシン名>.<tailnet>.ts.net/` を開きます。Android ではその Web をアプリ（APK）の中で開けます
- **接続**：Tailscale
- **AI**：Pi・Claude Code・Antigravity の CLI（`pi`・`claude`・`agy`）を、ホストのユーザーの設定と認証のまま動かします
- **利用者**：1 ホスト 1 ユーザー。友人は自分のホストを立てて使います

## 導入

[docs/setup.md](docs/setup.md) を見てください。GitHub Releases から取ってきたバイナリを置いて `sudo remoru host install` を実行します。

## ビルド

Go と Node.js が必要です。ホストは `web/dist` を埋め込むので、Web を先にビルドします。

```sh
(cd web && npm ci && npm run build)
CGO_ENABLED=0 go build -o remoru ./host/cmd/remoru
```

テスト：

```sh
go generate ./internal/protocol      # 型を変えたときだけ
gofmt -l . && go vet ./... && go test ./...
(cd web && npm test)
node scripts/check-i18n.mjs
```

## 構成

| ディレクトリ | 内容 |
|---|---|
| `host/` | Go のホスト |
| `web/` | Web クライアント |
| `android/` | Android アプリ（ホストの Web を開く殻） |
| `internal/protocol` | WebSocket のメッセージ型（Go が正） |
| `i18n/` | 日本語・英語の文言辞書 |
| `fonts/` | 同梱フォント（OFL） |
| `docs/design/` | 設計書 |

設計は [docs/design/](docs/design/README.md) が正です。開発の決まりは [CLAUDE.md](CLAUDE.md) にあります。

## ライセンス

[MIT](LICENSE)。同梱フォントは SIL Open Font License 1.1 です（[fonts/README.md](fonts/README.md)）。
