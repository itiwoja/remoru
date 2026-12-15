# 03. 構成・技術・配置・導入・運用

## 構成

```mermaid
flowchart LR
  web["Web クライアント\nTypeScript・ブラウザ"]
  exe["exe remoru-client（後の版）\nSlint・Windows / Linux"]
  apk["Android アプリ（APK）\nWebView・Kotlin"]
  subgraph host["remoru（Go・Linux / WSL2・systemd）"]
    webui[webui 静的配信]
    gw[gateway]
    sess[session]
    har[harness]
    sh[shell]
    git[gitops]
    fs[filesvc]
    st[(store SQLite)]
  end
  exe -.->|"ws://host:4649/remoru"| gw
  web <-->|"wss（tailscale serve）"| gw
  web -->|"GET /"| webui
  apk -->|"Web を開く（https）"| webui
  gw --> sess --> har & sh & git & st
  fs -.変更通知.-> sess
  har --> pi[Pi CLI] & cc[Claude Code CLI] & ag[Antigravity CLI]
  git --> remote[(Git リモート)]
```

## 技術

| 用途 | 採用 |
|---|---|
| 言語 | ホストは Go（最新の安定版）。標準ライブラリを優先し、足すライブラリは下の表のものだけ |
| Web のフォント | M PLUS 2・M PLUS 1 Code は、exe と共有する TTF を WOFF2 に変換したもの（字形は削らない）を `web/src/styles/style.css` の `@font-face` から参照し、Vite が `web/dist/assets/` に書き出してホストに埋め込む。WOFF2 は TTF の約 4 割の大きさ（2 本で約 8MB → 約 3.4MB）で、gzip した TTF より 3 割ほど小さく転送できる。CSP（`default-src 'self'`）が Google Fonts と `data:` のフォントを止めるため、`client.html` の `<link>` は使わない（ホストのバイナリが約 3.4MB 増える）。TTF と WOFF2 はリポジトリ直下の `fonts/` に置く（入手元・ライセンス・変換コマンドは `fonts/README.md`）。ロゴの「る」（Yuji Syuku の切り出し、約 2KB）は TTF のまま。ホストは `.woff2` を `font/woff2`、`.ttf` を `font/ttf` で返す |
| Web クライアント | TypeScript ＋ Vite。UI フレームワークは使わない |
| Web の Markdown・図 | Markdown は `marked` の字句解析（`Lexer`）だけを使い、要素は自分で組み立てる（`marked` の HTML の出力は使わない）。図は `mermaid`（`securityLevel: "strict"`）。mermaid は大きい（`web/dist` とホストのバイナリが約 5MB 増える）ので、初めて図を描くときに動的 import で読む。文字を測る入れ物と画像の中で字形がずれないよう、フォントは総称の `sans-serif` にし、ラベルは `htmlLabels: false`（SVG の文字）にする。CSP は緩めない。mermaid が文字を測る間に書くインラインのスタイルは CSP に止められ、コンソールに違反が出るが、図は描ける |
| Web の配信 | `net/http` ＋ `embed`（`web/dist` をホストのバイナリに埋め込む）。圧縮は `github.com/klauspost/compress/gzhttp` |
| 型の共有 | 正は Go の `internal/protocol` の struct。`tygo` で `web/src/protocol.gen.ts` を生成する。tygo で表せない共用体（`Part`・`ErrorDetails`）は、`tygo.yaml` の `frontmatter` に TS の定義を手で書いて足す。JSON の形が Rust 版と同じことは、メッセージごとの JSON のゴールデンテストで確かめる |
| WebSocket | `github.com/coder/websocket`。再接続はクライアントが自前で書く |
| シリアライズ | `encoding/json/v2`（nil のスライスも `[]` で出し、Rust 版と同じ形にする） |
| 保存 | SQLite（`modernc.org/sqlite`。cgo なし）。[04](04_data.md) |
| ID | ULID（`github.com/oklog/ulid/v2`） |
| git | git CLI を子プロセスで呼ぶ（clone・worktree） |
| ハーネス共通 | interface `Harness` でそろえる：実行の開始、イベント（本文・作業・ファイル編集・終了）の受け取り、中断、モデルと effort の一覧、その作業ディレクトリで使えるスラッシュコマンドの一覧、最新会話の再開、プロバイダーの一覧・登録・削除・ログイン、登録済みプロバイダーの使用量の取得。ハーネスを足すときはこれを1つ実装する |
| Pi | `pi --mode rpc` を子プロセスで起動し、標準入出力の1行1JSONで話す。続きは `--session-id`。モデルは RPC の `get_available_models`（認証のあるプロバイダーのモデルだけが返る。名前は `name`）、effort は `--thinking`（モデルの `thinkingLevelMap`）。要約は同じ起動で RPC の `compact`（応答の `summary`・`tokensBefore`・`estimatedTokensAfter`）を送り、実行の途中の自動の要約は `compaction_end` イベントから `compaction` パートにする。ツールと MCP は Pi の設定（`~/.pi/agent`）に任せ、remoru からは引数で変えない（端末の `pi` と同じに動く）。MCP のサインインは今は端末の `pi` の `/mcp` で行う。設定ディレクトリはホストのユーザーの pi-config（`~/.pi/agent`）を、モデル・コマンドの一覧、会話の再開・実行のすべてで `--agent-dir` により明示する。ログインは Pi の CLI に機械向けの口が無いため、ホストに埋め込んだ小さな ESM のスクリプトを `node` で起動し、Pi のパッケージ（`pi` の実体から上へたどって `package.json` の名前で見つける）の SDK `ModelRuntime` の `login` を呼ぶ。スクリプトとホストは標準入出力の 1 行 1 JSON で話す（進み具合・入力の求めを出し、答えを受け取る）。ログインできるプロバイダーの一覧も同じスクリプトで取る |
| Claude Code | `claude -p --output-format stream-json --verbose --include-partial-messages --permission-mode bypassPermissions` を実行ごとに起動し、入力を標準入力で渡して 1 行 1 JSON を読む。続きは `--resume <会話 ID>`、effort は `--effort`。モデルは `claude -p --input-format stream-json --output-format stream-json --verbose` に `initialize` の control_request を 1 行送り、応答の `models[]` のうち `overflow` でも `default` でもないものを使う（`value` を `--model` に渡す ID、`displayName` に `Claude ` を付けて名前、`supportedEffortLevels` を effort にする。ログインしているアカウントで使えるものが返る）。要約は `/compact` を送る。最新の会話は `~/.claude/projects/<cwd>/` の一番新しい `.jsonl`。ログインは `claude auth login --claudeai|--console`（出た URL を画面へ中継し、貼ったコードを標準入力へ書く）、ログアウトは `claude auth logout` |
| Antigravity | `agy --print= --input-format stream-json --output-format stream-json --dangerously-skip-permissions` を実行ごとに起動し、入力を標準入力の 1 行（`{"event":"user","message":{"content":…}}`）で渡して 1 行 1 JSON（`init`・`step_update`・`result`）を読む。続きは `--conversation <会話 ID>`、モデルは `agy models`（`ID<TAB>表示名`。表示名の末尾の `(High)` などの effort を外して名前にする）、effort は `--effort`。要約は `/compact`（`checkpoint` の段）。最新の会話は `~/.gemini/antigravity-cli/cache/last_conversations.json`。ログインは `agy login --no-browser`（Claude Code と同じく URL を中継してコードを書く）、ログアウトは `agy logout` |
| ハーネスの中断 | SIGTERM のあと、5 秒待って SIGKILL |
| シェル | `os/exec`。`Setpgid` でプロセスグループを作って起動する |
| ファイルの変化 | AI・シェルの実行の前と後にワークツリーを走査し（`.git` を除く。シンボリックリンクはたどらない）、大きさ・更新時刻・inode が変わったファイルの SHA-256 を比べる。同じセッションで実行が重なったら前の状態を共有する。fsnotify は Linux でサブディレクトリまで監視できず、ディレクトリごとに監視を足す仕組みが要るので使わない |
| ファイルの読み書き | `os.Root`（ワークツリーを根にした操作）。`..`・絶対パス・外を指すシンボリックリンクは、途中で差し替えられても外へ出られない |
| ログ | `log/slog` で標準エラーに出し、journald に任せる |
| CLI | 標準の `flag`。サブコマンドは自前で振り分ける |
| exe（後の版） | Slint 1.19 以降、Rust。下の「exe（後の版）」 |
| Android アプリ | Kotlin・Android Gradle Plugin。AndroidX などのライブラリは使わず、標準の `WebView` だけで作る。下の「Android アプリ（APK）」 |

## コードの構成

リポジトリの直下に Go のモジュール（`go.mod`）を置き、ホストを `host/`、Web クライアントを `web/`（npm）に分ける。両方が使う型の正 `internal/protocol` だけを直下に置く。依存は host と web から protocol への一方向だけで、host と web は互いのソースを参照しない（ホストが使うのは `web/embed.go` が埋め込む `web/dist` だけ）。ホストは `web/dist` を埋め込むので、`web/` を先にビルドする。

| 場所 | 役割 |
|---|---|
| `host/cmd/remoru` | `main`。CLI の振り分け |
| `internal/protocol` | WebSocket のメッセージ型（型の正） |
| `host/internal/gateway` | WebSocket の受付、Origin 検査、トークン認証、同時接続1台の管理 |
| `host/internal/webui` | `web/dist` の配信、セキュリティヘッダ |
| `host/internal/id` | ULID の生成と、パスにつないでよい ID かの確認 |
| `host/internal/token` | ペアリングトークンの生成・保存・照合（`serve` と `token` が使う） |
| `host/internal/dispatch` | 処理が共有する口：応答とイベントの送り先、実行の中断、セッションごとの開始と排他（巻き戻し・削除の最中に実行を始めさせない）、ファイルの変化の収集 |
| `host/internal/session` | リクエストの振り分け（ディスパッチャ）、セッションごとの AI の取りまとめ、中断、履歴保存の指示 |
| `host/internal/attach` | チャットに添えた画像の検査・保存（`attachments/<session_id>/`）と、本文に足す `[Attached image: <パス>]` の行 |
| `host/internal/harness` | interface `Harness` と実装（下位パッケージ `pi`・`claudecode`・`antigravity`）、子プロセスの停止、`ai.models` / `ai.commands` / `ai.providers` / `ai.provider.*` / `ai.login.*` / `ai.usage` の処理 |
| `host/internal/shell` | `!` の実行、末尾 10MB の保持、SIGINT、exit code |
| `host/internal/gitops` | clone・worktree・削除、失敗理由の整形 |
| `host/internal/issues` | `issue.*`：登録したリポジトリの GitHub の Issue とプルリクエストを REST API で読み、Issue の起票・コメント・担当を書く（認証は `GH_TOKEN`・`GITHUB_TOKEN`・`gh auth token`） |
| `host/internal/filesvc` | ファイルの読み書き、変更の監視、保存時の衝突判定 |
| `host/internal/store` | SQLite の読み書きと移行、`dump` / `export` / `verify` の読み取り |
| `host/internal/utf8stream` | 区切りで割れて届くバイト列を UTF-8 の文字列にする（シェルと `export`） |
| `host/internal/install` | `install` と実行者側ステップ |
| `host/internal/cli` | `serve` / `token` / `dump` / `export` / `verify` |
| `web/` | Web クライアント。保存先はブラウザ。`web/embed.go` が `dist` を `embed` する。`web/src` の分け方は下の表 |
| `android/` | Android アプリ（Gradle のプロジェクト）。ホストの Web を開く殻だけで、`web/` のソースも `internal/protocol` も参照しない。下の「Android アプリ（APK）」 |

- Rust 版（ホスト・exe・protocol の crate）は main から外し、`v0.1.0-rc.2` のタグに残す。exe を作るときはそこから持ってくる

`web/src` は機能ごとのフォルダに分ける。フォルダの外から使うものは各フォルダの `index.ts` から出し、ほかのフォルダの中のファイルを直接 import しない。

| 場所 | 役割 |
|---|---|
| `main.ts` | 起動。各画面を組み立ててつなぐ |
| `protocol.gen.ts` | `internal/protocol` から生成した型（手で直さない） |
| `core/` | どの機能も使う土台：文言（`i18n`）、接続の状態（`state`）、メッセージとエラーの描画（`render`） |
| `conn/` | WebSocket の接続・再接続・トークンと言語の保存、接続画面 |
| `bridge/` | 要求と応答の対応づけ、イベントを各画面へ配る、シェルの履歴とライブ出力の突き合わせ |
| `layout/` | 画面の骨組み：サイドバー（リポジトリ・ワークツリー・セッション）、設定（プロバイダーの登録を含む）、削除の確認、Issue のページ（`issues-page.ts`。プルリクエストの差分とレビューは `pull-view.ts`） |
| `chat/` | チャット：入力・送信・中断・モデル選択・巻き戻し、履歴の表示 |
| `files/` | ファイル：ツリー・エディタ・差分・保存時の衝突 |
| `shell/` | `!` の実行と出力 |
| `styles/` | CSS |

## 動き方

- ホストは1プロセス。子プロセスはハーネス（Pi・Claude Code・Antigravity）・git・シェル・`gh auth token`（Issue の認証）だけで、ほかは goroutine
- DB への書き込みは1つの接続に集めて順に行う（[04 の決まり](04_data.md#決まり)）
- ディスパッチャは `repo.*`・`tree.*` と `chat.send`・`chat.compact` を専用キューで順に処理し（git を待つ間もほかを止めない）、`chat.abort` を含むほかはその場で処理する。`chat.send` を削除と直列化するのは、`tree.delete`・`repo.delete` が走る前に実行を始めさせないため
- 履歴はチャンクを受け取ってから 500ms 以内に保存する（続けて来た本文はまとめて1回で書く）。クラッシュで失うのは最後の 500ms 分まで
- ホストの起動時、`status: running` のまま残っているメッセージを `interrupted` に直す
- クライアントの切断では AI・シェルの実行を止めない

## 配置

### ホスト

ホストは `sudo remoru host install` を実行した本人（`SUDO_USER`）として動く。シェル・git・ハーネスもこのユーザーの権限・ホーム・設定（`~/.ssh`、`gh`、`~/.pi`、`~/.claude`、`~/.gemini`・`~/.agents`）で動く。下の `~` はこのユーザーのホーム。

| パス | 中身 | 権限 |
|---|---|---|
| `~/.local/share/remoru/` | データディレクトリ | 0700 |
| `~/.local/share/remoru/remoru.db` | DB（横に `-wal`・`-shm` ができる） | 0600 |
| `~/.local/share/remoru/token` | ペアリングトークン | 0600 |
| `~/.local/share/remoru/attachments/<session_id>/` | チャットに添えた画像（`chat.send` の `images`）。スレッドを消すと消す | 0700（ファイルは 0600） |
| `~/remoru/repos/` | リポジトリの既定保存先 | 0755 |
| `/etc/systemd/system/remoru.service` | unit。`User=<実行者>`、`ExecStart=remoru host serve`、`Restart=on-failure` | — |

- AI のクレデンシャルは remoru のデータに置かない。設定のプロバイダー登録とログイン（[01](01_requirements.md#ai-のプロバイダー登録)）はハーネスの保存先（Pi は `~/.pi/agent/auth.json`・`models.json`）に書く。Claude Code は `claude auth login`、Antigravity は `agy login --no-browser` を子プロセスで動かし、出た URL を画面へ中継して、画面で貼ったコードを標準入力へ書く（共通の部品 `harness.CLILogin`）。トークンはハーネスが保存し、remoru が読むのは使用量取得（`ai.usage`）のためにホスト内から外部 API を呼ぶときだけとし、クライアントへは返さない。Claude Code のログインでは、ホストの画面でブラウザを開かせないよう `BROWSER`・`DISPLAY`・`WAYLAND_DISPLAY` を外す
- `install` は実行者のログインシェルの `PATH` を unit の `Environment=PATH=` に書く。nvm や `~/.local/bin` に入れた CLI（pi・claude・agy）を systemd からも見つけるため
- 待ち受けは `127.0.0.1:4649` と Tailscale の IPv4（`tailscale ip -4`）だけ。`0.0.0.0` では開かない。WebSocket は `/remoru`、それ以外のパスは Web の配信
- 環境変数は次の3つと `PATH` だけ。`install` で `--port` / `--data-dir` を指定したら、unit の環境変数に書く

| 変数 | 既定 |
|---|---|
| `REMORU_PORT` | `4649` |
| `REMORU_DATA_DIR` | `~/.local/share/remoru` |
| `REMORU_LOG_LEVEL` | `info` |

### exe（後の版）

初版では出さない。下は出すときのための記録（Rust ＋ Slint の実装は `v0.1.0-rc.2` のタグにある）。

- exe の GUI は Slint 1.19 以降（`.slint` と Rust ロジックを分ける）。winit ＋ソフトウェア描画（`renderer-software`）。femtovg（OpenGL）は GPU ドライバの分だけで Windows の実メモリが 170〜205MB になり、80MB を超えるため使わない
- フォントは M PLUS 2・M PLUS 1 Code（可変ウェイト）と、ロゴの「る」だけを切り出した Yuji Syuku を `import "x.ttf"` で埋め込む（すべて OFL。exe が約 8MB 増える）。CSS の行の高さは `line-height-factor` で合わせる（本文 1.297・カード 1.256・エディタ 1.337）
- Slint の TextInput は1行あたり約 10KB 使う（2MB のファイルで数百MB）。ファイル表示（SCR-012）とシェルの出力は1行を1要素にして `ListView` で見えている行だけ作る。会話の一覧も `ListView`
- WebSocket は tokio-tungstenite。接続タスクと UI のイベントループをチャネルで分ける。ログは標準エラー
- 型は Go の `internal/protocol` に合わせて Rust 側に用意する（生成の方法は exe を作るときに決める）

設定は `config.toml`。Windows は `%APPDATA%\remoru\`、Linux は `~/.config/remoru/`（ファイル 0600・ディレクトリ 0700）。Windows では権限ビットを使わず、`%APPDATA%` の既定のユーザー ACL に任せる。保存は一時ファイルに書いてから rename する。

```toml
[[hosts]]            # 接続先ごとに1つ
name = "dev-server-01"
address = "dev-server-01:4649"  # ポートを省いたら 4649。ws:// は付けない
token = "…"

[ui]
last_host = "dev-server-01"  # 起動時に自動で接続する先（最後に接続できた hosts.name）
language = "ja"      # ja / en。無ければ OS のロケールが ja なら ja、それ以外は en
theme = "system"     # light / dark / system
sidebar_width = 264
file_pane_width = 400

[chat."<sessionId>"]   # SCR-006 で選んだ内容。スレッドごと
harness = "pi"
model = "anthropic/claude-sonnet-5-5"
effort = "medium"    # 無ければ省く
```

- 要求の `id` は、UI と接続タスクが共有するカウンタから振る（UI が応答の `ref` と対応させるため）。切断・接続先の変更で、応答を待っている要求はすべて失敗にする。期限は 30 秒（Web と同じ）

- `AUTH_FAILED` を受けても保存済みのトークンは消さず、SCR-002 にエラーを出して入れ直しを待つ
- 生存の判定：最後に何か（ping を含む）を受け取ってから 70 秒（ホストの ping 30 秒×2＋余裕）受け取れなければ、切断として再接続する
- 再接続の待ち時間は 1 秒から倍にして最大 10 秒（Web と同じ）。通信が戻ってから 30 秒以内につなぎ直す目標のため。戻った瞬間に試行の途中でも、試行の期限 10 秒＋待ち 10 秒＋接続でおさまる
- 1 回の試行の期限は、WebSocket の確立に 10 秒、確立から `conn.welcome` までに 10 秒
- 文言辞書は `build.rs` で `i18n/ja.json` から Slint の構造体を作り、`.slint` からはフィールドとして参照する。キーの誤りはビルドで落ちる

### Web

- 再接続の待ち時間と 1 回の試行の期限は exe と同じ（1 秒から倍にして最大 10 秒）。Web はブラウザが確立を受け持つので、ソケットを作ってから `conn.welcome` までを 10 秒とし、来なければソケットを閉じて次を待つ
- 生存の判定：つながった後、最後に何か受け取ってから 60 秒（ホストの `host.status` 25 秒×2＋余裕）受け取れなければ、ソケットを閉じて切断として再接続する。ブラウザは WebSocket の ping を JavaScript に見せないため、exe の 70 秒とは目印が違う
- 再接続を待っている間に、ブラウザの `online` イベントか、タブが見える状態になった（`visibilitychange`）、または Android アプリからの復帰・通信変化通知（`remoru:resume`）を受けたときは、待ちを打ち切ってすぐつなぎ直し、待ち時間を 1 秒に戻す。接続試行中（`conn.welcome` 待ち）に通信が戻った・一定時間以上詰まっていた場合も古いソケットを捨ててすぐつなぎ直す。接続中とみなしている状態で復帰したときは、最後の受信からの実経過時間（`Date.now()`）が 60 秒以上なら即座に切断とみなしてつなぎ直し、3 秒以上経っていれば `conn.resync` で疎通を確かめ、5 秒以内に応答が無ければソケットを捨ててすぐつなぎ直す
- localStorage に `remoru.token`・`remoru.ui`・`remoru.hosts`（他のホストのリンク）・`remoru.chat` を置く。「記憶しない」を選んだらトークンは sessionStorage に置く
- `remoru.chat` は `{ [sessionId]: { harness, model, effort } }`。SCR-006 で選んだ内容をスレッドごとに覚える。ブラウザ単位で、別端末・exe とは共有しない
- トークン付きリンク `…/#t=<token>` を開いたら、トークンを保存して `history.replaceState` で `#` 以降を消す
- ホストの更新：ホストが入れ替わるとソケットが切れてつなぎ直すので、つなぎ直したとき（最初の接続では見ない）に `/`（index.html は `no-cache`）を取り直し、入口のスクリプト（`<script type="module" src="/assets/index-<ハッシュ>.js">`）が今の画面と違えば `location.reload()` で新しい Web に読み直す。チャットの入力欄に送っていない文字があるか、保存していないファイルの編集・答えていない保存時の衝突があるあいだは読み直さず、5 秒ごとに確かめて無くなったら読み直す。入口が分からない画面（Vite の開発サーバー）では見ない。ホストの版（`hostVersion`）は開発のビルドで変わらないので使わない。Android アプリもこの Web なので、画面とホストの変更は APK を入れ直さずに届く

### Android アプリ（APK）

ホストが配信する Web を `WebView` で開く殻。画面・接続・再接続・トークンの保存は Web のものをそのまま使い、APK は Web の機能を持たない。Web の資産を APK に同梱しないのは、同梱すると Origin がホストと違い gateway の Origin 検査を緩めることになり、ホストを更新するたびに APK も作り直すことになるため。

- 対象は Android 11（API 30）以上で、Android System WebView 111 以上（Web を Vite の既定の `build.target`＝`baseline-widely-available`、chrome111 で書き出すため。古い WebView では構文の誤りで何も出ない）。WebView が古ければ開かずに、そう告げて Google Play の WebView のページを開くボタンを出す（Vite を上げて既定が変わったら `MIN_WEBVIEW_MAJOR` も直す）。スマートフォンでも開けるが、Web はモバイル幅（800px 以下）の UI を持たないので、タブレットか横向きを前提にする（[README](README.md)「初版に入れないもの」）。端末に Tailscale のアプリを入れ、同じ tailnet にログインしておく
- 起動すると、保存した接続先の URL を開く。無ければ接続先の画面を出す：URL の欄（`https://<マシン名>.<tailnet>.ts.net/`。スキームを省いたら `https://` を付ける）と「開く」。`https` 以外は受け付けない（ホストは `127.0.0.1` で待ち、tailnet へは `tailscale serve` の HTTPS で出すため）。`remoru host token --link` のリンク（`…/#t=<token>`）を貼ってもよい。`#` 以降は保存せず、最初の読み込みにだけ付けて Web にトークンを保存させる。最初の読み込みが失敗したときは、ページが読めるまで「再試行」も `#` 以降を付けて開く
- 接続先はアプリの `SharedPreferences` に置く（`#` 以降を除いた URL）。トークン・`remoru.ui` などは Web が `WebView` の localStorage に置く
- 接続先と同じオリジン（スキーム・ホスト・ポート）の移動だけ `WebView` の中で開く。それ以外（AI の本文のリンク・プロバイダーのログインの URL・他のホストのリンク）は `ACTION_VIEW` で外のブラウザに渡す。`target="_blank"` も同じ（`setSupportMultipleWindows(false)`）
- 本体のページが読めない（名前が引けない・つながらない・TLS の誤り）ときは、`WebView` を隠して理由と「再試行」「接続先を変える」を出す。TLS の誤りは通さない（`onReceivedSslError` は既定のまま取り消す）。TLS の誤りと古い WebView の案内以外の通信エラーでエラー画面を出しているあいだに、アプリへ戻った（`onResume`）ときや端末のネットワーク・VPN の状態が変わった（`ConnectivityManager.NetworkCallback`）ときは、自動で再読み込みを試みる
- バックグラウンドから戻ったときや端末のネットワーク・VPN（Tailscale など）が切り替わったときは、`WebView` に `remoru:resume` イベントを送って Web の再接続・疎通確認をすぐ走らせる。バックグラウンド中に `WebView` のレンダラープロセスが OS に終了された（`onRenderProcessGone`）ときは、アプリを落とさず `WebView` を作り直して接続先を開き直す
- 接続先を変えるのは、上の画面とランチャーのショートカット「接続先を変える」から
- 画像の添付（`<input type="file">`）は `onShowFileChooser` で端末のファイル選択を開く。複数選んだ結果は `ClipData` に入る（`FileChooserParams.parseResult` は `data` しか見ない）ので、両方から取る
- `WebView` の設定：JavaScript・DOM Storage を有効、ファイル・content の URL は読ませない、混在コンテンツは止める。画面の回転・キーボードで Activity を作り直さない（`configChanges`）。全バージョンで edge-to-edge（システムバーを透明）にして `WebView` を画面いっぱいに広げ、上下にアプリ側の帯を出さない。システムバーとディスプレイカットアウトの余白は CSS カスタムプロパティ（`--android-inset-*`）として Web に渡し、キーボード（IME）が出ているあいだは `WebView` の下マージンをキーボードの高さにして `--android-inset-bottom` を `0px` にする（接続先設定・エラー画面のネイティブパネルはシステムバーとキーボードの分だけ余白を空ける）。ライト・ダークの切り替え（`uiMode`）でも作り直さないので、アプリが描く部分の色とシステムバーのアイコン色は自分で塗り直す
- 通知（Web の `Notification`）は `WebView` に無いので出ない。必要になったら JavaScript のブリッジで足す
- 文言は `i18n/ja.json`・`i18n/en.json` の `android.` で始まるキーから、ビルドの前に `values/strings.xml`（en）と `values-ja/strings.xml` を生成する（生成物はコミットしない）
- アイコンは Web の `brand-mark` と同じ形（紙の色の地・「る」・赤い点）。「る」は `fonts/YujiSyuku-ru.ttf` の字形を path にしたもの
- ビルド：JDK 17 以上と Android SDK で `(cd android && ./gradlew assembleRelease)`。署名の鍵は `android/keystore.properties`（コミットしない）に置く。無ければ debug の鍵で署名する（手元で入れて試す用）。版は `-PversionName=<版>`（タグから `v` を外したもの）で渡し、versionCode はそこから作る：`major×1000000＋minor×10000＋patch×100＋末尾`（末尾は `-rc.N` なら N（1〜98）、正式版は 99。開発のビルド `0.0.0-dev` は 1）

#### APK の更新

APK 自体（`android/`）の変更は、GitHub Releases の APK からアプリが自分を更新する。Play ストアを通さずに入れたアプリなので、端末によっては毎回の確認の画面で「更新」を押す。

- リリースの CI（上の「配布」）が、Secrets の鍵で署名した `remoru-<版>.apk` をリリースに置く。Secrets は `ANDROID_KEYSTORE_BASE64`（keystore を base64 にしたもの）・`ANDROID_KEYSTORE_PASSWORD`・`ANDROID_KEY_ALIAS`・`ANDROID_KEY_PASSWORD`（無ければ keystore と同じ）。更新は同じ鍵でしか入らないので、タグのビルドで鍵が無ければ CI を止める。鍵を変えたり debug の鍵の APK から移ったりするときは、一度アンインストールして入れ直す
- アプリは画面に戻るたび（`onResume`）、前に見てから 6 時間たっていれば `https://api.github.com/repos/itiwoja/remoru/releases/latest` を認証なしで見る（API は 1 時間 60 回まで）。`latest` は公開した正式版だけ（下書き・プレリリースは返らない）。`tag_name` を上の版の規則で比べ、入っている版より新しく、名前が `.apk` で終わる資産があれば「新しい版があります」と「更新」「あとで」を出す。入っている版が上の形でない（開発のビルド）ときは見ない
- 「更新」で、資産の `browser_download_url`（`https://github.com/` で始まるものだけ）を落として `PackageInstaller` のセッションに書き、資産の `digest`（`sha256:…`）があれば照らしてから確定する。Android 12 以上では `USER_ACTION_NOT_REQUIRED` を付ける（自分自身の更新なら確認を省けることがある）。確認が要れば、結果を受ける `InstallReceiver` が確認の画面を出す。署名が入っているものと違う APK は Android が断る
- 初めての更新では「提供元不明のアプリ」の許可（`REQUEST_INSTALL_PACKAGES`）が要る。無ければ設定の画面を開き、許可して戻ったら続けて入れる

## CLI

| コマンド | 動作 |
|---|---|
| `remoru host install [--port] [--data-dir] [--repos-root] [--no-serve] [--serve-port] [--no-wsl-task]` | 下の「導入」の手順を行う |
| `remoru host serve` | 本体。systemd から起動する |
| `remoru host token --show / --reissue / --revoke` | トークンの表示・再発行・失効 |
| `remoru host token --link` | トークン付きの Web リンクを出す。人に送らないよう添える |
| `remoru host dump [--out FILE]` | DB の一貫した写しを 1 ファイルに書く。稼働中でも使える |
| `remoru host export` | スレッドごとに人が読める形で出す |
| `remoru host verify` | DB の整合性（参照切れ・チャンク数・壊れた JSON）を調べる |

- `dump` / `export` / `verify` は DB を読み取り専用で直接開く。WAL なので `serve` の稼働中でも開け、1 つの読み取りトランザクションで読むので一貫した内容になる。`serve` との通信（ソケットなど）は使わない
- `dump [--out FILE]` は `VACUUM INTO` で DB の一貫した写しを 1 ファイルに書く。既定の `FILE` は `./remoru-<日時>.db`。出力先がすでにあれば断る（DB 自身を含む）。戻すときはサービスを止めて `remoru.db` を置き換え、`-wal`・`-shm` を消す
- `export [--out DIR]` はスレッドごとに `DIR/<リポジトリ名>/<ブランチ>.md` を書く。既定の `DIR` は `./remoru-export`。書き出しは、出力先ルートを開いた FD から 1 段ずつリンクをたどらずに開き、既存のファイルは切り詰めず、同じディレクトリの一時ファイルに書いてから置き換える（失敗したら一時ファイルを消す）。メッセージごとに見出し（`seq`・発言者・種類・ハーネスとモデル・状態・日時）を付け、シェルはコマンドと出力を 4 文字下げのコードブロックで書く（出力に ``` があっても崩れない）。シェル出力の UTF-8 の持ち越しはメッセージごとに閉じる。出力のファイル名・ディレクトリ名は 255 バイトに収まるよう UTF-8 の境界で切り詰め、切ったときは元の名前の 8 桁のハッシュを付ける
- `verify` は `PRAGMA integrity_check`、参照切れ（行を名指しする照合と `PRAGMA foreign_key_check`、`last_seq` を超える `seq`）、JSON の列が壊れていないか（`json_valid`）、シェル出力のチャンクの番号・大きさと `output_bytes`・`output_truncated` が合うかを調べる
- `verify` は問題を 1 件 1 行で出し、問題があれば終了コード 1 で終わる
- トークンの認証は `conn.hello` ごとにトークンファイルを読み直す（書き込みは一時ファイル＋`rename`）。`serve` の稼働中でも `--reissue` / `--revoke` が即座に効く
- `--revoke` はトークンファイルを空にして `conn.hello` を全拒否する。復帰は `--reissue`（ファイルが無ければ勝手に生成し直すので、失効に削除は使わない）
- `token --link` は `tailscale serve status --json` から、`/` を `127.0.0.1:<port>` へ転送している HTTPS の入口を探し、`https://<マシン名>.<tailnet>.ts.net[:<公開ポート>]/#t=<token>` を出す（443 番を優先する）。公開していない・tailscale が使えない環境では `http://127.0.0.1:<port>/#t=<token>` に戻し、公開していないときはそう添える

## 導入

### `install` がすること

1. 環境を調べる。次の場合は中断して直し方を出す

   | 状態 | 案内 |
   |---|---|
   | systemd がない | systemd のある Linux で動かす |
   | WSL2 で systemd が無効 | `/etc/wsl.conf` に `[boot]` `systemd=true` を書き、`wsl --shutdown` |
   | WSL1 | `wsl --set-version <ディストロ> 2` |
   | 権限が足りない | 管理者で実行し直す |
   | `SUDO_USER` がない（root で直接実行した） | 普段使うユーザーから `sudo` で実行し直す |
   | `--data-dir` / `--repos-root` が `/mnt/*` | WSL2 の ext4 上を指定する |

   - 次の場合は中断せず、入れ方を表示して続ける：`pi`・`claude`・`agy` が `PATH` にない（既定の `pi` が無いときは強めに出す）

2. データディレクトリ・リポジトリ置き場（所有者は実行者）・unit を作り、`systemctl enable --now` する
3. トークンを発行して表示する
4. `tailscale` にログインしていれば、HTTPS の公開ポート（既定 443、`--serve-port` で変える）を `127.0.0.1:<port>` へ向ける。443 番なら `tailscale serve --bg <port>`、それ以外は `tailscale serve --bg --https=<公開ポート> http://127.0.0.1:<port>`。ない・未ログインなら、コマンドを表示するだけにする
   - 実行する前に `tailscale serve status --json` を読み、公開ポートの `/`（または TCP の転送）をすでに Remoru 以外が使っていれば上書きしない。serve をせずに続け、空いているポート（8443・10000・4443・9443 の順）で公開する `--serve-port` とコマンドを示す。設定を読めないときも上書きを避けて serve をせず、手で実行するコマンドを示す
   - すでに Remoru を指しているなら同じ設定でもう一度実行する（何度実行しても壊れない）
   - `--serve-port` は待ち受けるポートと同じ番号にできない（`serve` は Tailscale の IPv4 の同じ番号で待ち受けるため）。同じなら何も変えずに中断する
5. WSL2 なら、`schtasks.exe` で Windows のタスク「Remoru Host (WSL)」を登録する。ログオン時に `wsl.exe -d <ディストロ> --exec /bin/sleep infinity` をウィンドウなしで動かし、WSL2 を起こして止めない。登録に失敗しても常駐は続け、手で登録するコマンドを出す
6. Web リンク `https://<マシン名>.<tailnet>.ts.net[:<公開ポート>]/` を表示する（公開できなかったときは `http://127.0.0.1:<port>/`）。WSL2 なら「Windows のスリープ中は止まる」と添える

- `--no-serve` は 4 の `tailscale serve` をしない（常駐はさせる）。`--no-wsl-task` は 5 をしない
- 実行者のホーム・uid は `/etc/passwd` から、ログインシェルの `PATH` は `sudo -u <実行者> -i printenv PATH` で取る。取れなければ今の `PATH` を使い、そう表示する
- データディレクトリ・リポジトリ置き場・DB・トークンの作成と書き込みは、root ではなく実行者の権限で行う（実行ファイルを `runuser` / `setpriv` / `sudo -u` で再実行する隠しサブコマンド `remoru host install-user-step`）。root が書くのは unit と、`systemctl`・`tailscale`・`schtasks.exe` の実行だけで、実行者のパスを chown しない。`--data-dir` と `--repos-root` は、同じ場所や入れ子にしない。実行者側ステップはシンボリックリンクを解決した実体で、同一・入れ子と `/mnt/*` を作成の前に拒否する
- サービスの稼働中（`systemctl is-active`）は、DB の設定（`config.repos_root`・`install_done`）を書き換えず前回のままにし、そう表示する。`--repos-root` を付けた再実行は、DB の `config.repos_root`（稼働中でも読み取り専用で読める）と同じときだけ通し、違うときは `sudo systemctl stop remoru` を案内して中断する
- 2 回目以降の実行でも壊さない。トークンは作り直さず、unit が変わったときだけサービスを再起動する
- WSL2 の判定：`/proc/sys/fs/binfmt_misc/WSLInterop` か `WSL_DISTRO_NAME` があれば WSL2。PID 1 が systemd でなければ systemd 無効
- WSL2 では Tailscale を WSL2 の中に入れる

### 手順書

1. （WSL2 のみ）systemd を有効にし、WSL2 の中に Tailscale を入れてログインする
2. （初回のみ）Tailscale の管理画面で MagicDNS と HTTPS 証明書を有効にする
3. `remoru` を置いて `sudo remoru host install` を実行し、トークンと Web リンクを控える
4. Web のリンクを開いてトークンを入れる（`token --link` のリンクなら不要）
5. Web の設定のプロバイダータブで API キーを登録するか、「ログイン」でアカウントにログインする
6. 常に使うなら、Windows の電源設定でスリープを切る（WSL2 のみ）

### 配布

- `v*` のタグを push すると、GitHub Actions が下のファイルを作り、GitHub Releases の下書きに置く。版に `-` が入るタグ（`v0.1.0-rc.1` など）はプレリリースにする。公開は手で行う
- ホストは `CGO_ENABLED=0` で静的にビルドする（glibc の版を問わない）

| ファイル | 中身 |
|---|---|
| `remoru-<版>-x86_64-linux.tar.gz` | ホスト。実行ファイルは `remoru`。Web を埋め込む |
| `remoru-<版>.apk` | Android アプリ。Secrets の鍵で署名する（上の「APK の更新」） |
| `SHA256SUMS` | 上のファイルの SHA-256 |

- exe のファイル（`remoru-client-…`）は exe を出す版で足す
- 手順書は `docs/setup.md` の 1 ページ（上の「手順書」の順）

## 障害時の動き

| 起きたこと | クライアント | ホスト |
|---|---|---|
| 通信が切れた | 切断バナーを出し、送信を止め、自動で再接続する。下書きは残す | 実行と保存を続ける。再接続したら続きを送る |
| ホストが再起動した | 再接続し、スレッドを読み直す | systemd が起動し、DB から状態を戻す |
| WSL2 で Windows がスリープ・ログオフ | 戻るまで「切断」のまま再接続を続ける | WSL2 ごと止まる。ログオンで戻る。止まっていた実行は「中断」として残す |
| ハーネスが異常終了 | エラーを出す | 途中までを保存する。自動で再起動しない |
| シェルが終わらない | 出力を見ながら中断できる | 出力の保持を続ける |

## 運用

- バックアップは `remoru host dump` を手で実行する。DB ファイルを直接コピーするのはサービスを止めているときだけ
