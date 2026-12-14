# Remoru 設計書

自宅サーバー（ホスト）に開発のすべてを集約し、クライアントから Tailscale 経由で操作する。

| 文書 | 内容 |
|---|---|
| [01_requirements.md](01_requirements.md) | 機能・非機能 |
| [02_ui.md](02_ui.md) | 画面 |
| [03_architecture.md](03_architecture.md) | 構成・技術・配置・導入・運用 |
| [04_data.md](04_data.md) | 保存（SQLite） |
| [05_api.md](05_api.md) | 通信（WebSocket） |

UI の見た目の正は `ui/mock/client.html`（モック）。

## 概要

- **ホスト**：Linux または WSL2（systemd 有効）で常駐する単一バイナリ `remoru`（Go 製）。`install` を実行した本人のユーザーとして動く。リポジトリ・ワークツリー・AI・シェル・履歴をすべて持つ
- **クライアント**：表示と操作だけを行う。初版は Web だけ
  - Web：ホストが配信する。ブラウザで `https://<マシン名>.<tailnet>.ts.net/` を開く
  - exe `remoru-client`（Slint 製、Windows / Linux）は後の版で出す。Web と同じ機能にする。exe の項はそのときのための記録として残す
  - Android アプリ（APK）：ホストの Web を `WebView` で開く殻。接続先の URL を覚え、起動したらそれを開く。新しい版は GitHub Releases から自分を更新する（[03](03_architecture.md#android-アプリapk)）
- **接続**：Tailscale
- **AI**：ハーネスは Pi・Claude Code・Antigravity。ホストに入っている `pi`・`claude`・`agy` の CLI を、ホストのユーザーの設定と認証のまま動かす。モデルの欄でハーネスごとにモデルを選ぶ。OpenCode は載せない（2026-12-13 に決定。Claude Code・Antigravity は同じ日に足すと決めた）
- **利用者**：1ホスト1ユーザー。友人は自分のホストを立てて使う

## 目標

- ホストの導入からクライアントの初回接続まで 10 分以内・手順書1ページ
- ホストの idle 時の実メモリ 50MB 以下（exe は出す版で 80MB 以下）
- ホストを再起動しても、同じプロジェクト・履歴から再開できる

## 初版に入れないもの

- Windows ネイティブのホスト、WSL1
- exe（後の版で出す）
- Web クライアントのインターネット公開（Tailscale Funnel 等）
- リレーサーバー・NAT 越えの自前実装
- マルチユーザー・権限管理
- ハーネス codex / deepseek
- 1ワークツリーで複数セッション
- モバイル幅（800px 以下）の UI
- ファイルプレビュー（md / mermaid / html / 画像）
- 履歴の全文検索、履歴の容量上限、バックアップの自動化
- キーチェーン連携、クレデンシャルの暗号化
- 対話的な標準入力が要るシェルコマンド

## 用語

| 用語 | 意味 |
|---|---|
| ハーネス | ホスト上で AI コーディングを行う実行系（Pi / Claude Code / Antigravity） |
| ワークツリー | ブランチごとの作業コピー。1ブランチに1つ |
| セッション | ワークツリーに1つだけ紐づく会話。1セッション＝1スレッド |
| ペアリングトークン | クライアントがホストに接続するための秘密の文字列。ホストが発行する |
