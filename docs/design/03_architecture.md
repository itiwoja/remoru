# 03. 構成・技術・配置・導入・運用

## 構成

```mermaid
flowchart LR
  exe["exe remoru-client\nSlint・Windows / Linux"]
  web["Web クライアント\nTypeScript・ブラウザ"]
  subgraph host["remoru（Linux / WSL2・systemd）"]
    webui[webui 静的配信]
    gw[gateway]
    sess[session]
    har[harness]
    sh[shell]
    git[gitops]
    fs[filesvc]
    st[(store redb)]
  end
  exe <-->|"ws://host:4649/remoru"| gw
  web <-->|"wss（tailscale serve）"| gw
  web -->|"GET /"| webui
  gw --> sess --> har & sh & git & st
  fs -.変更通知.-> sess
  har --> cc[Claude Code CLI] & oc[OpenCode API]
  git --> remote[(Git リモート)]
```

## 技術

| 用途 | 採用 |
|---|---|
| 言語 | Rust（stable）＋ tokio |
| exe の GUI | Slint（`.slint` と Rust ロジックを分ける） |
| Web クライアント | TypeScript ＋ Vite。UI フレームワークは使わない |
| Web の配信 | axum ＋ rust-embed（`web/dist` をホストのバイナリに埋め込む） |
| 型の共有 | ts-rs で `remoru-protocol` の型から `web/src/protocol.gen.ts` を生成する |
| WebSocket | ホスト axum、exe tokio-tungstenite。再接続は自前で書く |
| シリアライズ | serde / serde_json |
| 保存 | redb |
| git | git CLI を子プロセスで呼ぶ（clone・worktree） |
| Claude Code | 公式 CLI を起動し、ストリーミング JSON で読む。中断は SIGTERM のあと SIGKILL |
| OpenCode | API を reqwest で呼び、ストリーミングで受ける |
| シェル | tokio::process。プロセスグループで起動する |
| ファイル監視 | notify。ワークツリーの中だけ |
| ログ | tracing。ホストは journald、exe は標準エラー |
| exe の設定 | TOML。場所は dirs で決める |

## コードの構成

cargo workspace の3 crate と、npm の `web/`。依存は host・client・web から protocol への一方向だけ。ホストは `web/dist` を埋め込むので、`web/` を先にビルドする。

| crate | モジュール | 役割 |
|---|---|---|
| remoru-protocol | messages | WebSocket のメッセージ型 |
| remoru-host | gateway | WebSocket の受付、Origin 検査、トークン認証、同時接続1台の管理 |
| | webui | `web/dist` の配信、セキュリティヘッダ |
| | session | セッションごとの AI・シェルの取りまとめ、中断、履歴保存の指示 |
| | harness | Claude CLI の起動と読み取り、OpenCode API、モデル一覧、サインイン、クレデンシャル |
| | shell | `!` の実行、末尾 10MB の保持、SIGINT、exit code |
| | gitops | clone・worktree・削除、失敗理由の整形 |
| | filesvc | ファイルの読み書き、変更の監視、保存時の衝突判定 |
| | store | redb の読み書き |
| | cli | `install` / `serve` / `token` / `dump` / `export` / `verify` |
| remoru-client | ui | Slint の描画、テーマ・文字サイズ・辞書、OS 通知 |
| | state | スレッド・ファイルツリー・接続状態・下書き |
| | conn | WebSocket 接続、再接続、送信キュー |
| | config | `config.toml` の読み書き |
| web | ui / state / conn | client と同じ役割。保存先はブラウザ |

## 動き方

- ホストは1プロセス。子プロセスはハーネス（Claude CLI）・git・シェルだけで、ほかは tokio のタスク
- redb への書き込みは1つのストアタスクに集めて順に行う
- 履歴はチャンクを受け取るたびにすぐ保存する。クラッシュで失うのは最後の1チャンクまで
- クライアントの切断では AI・シェルの実行を止めない
- exe は接続タスクと UI のイベントループをチャネルで分ける

## 配置

### ホスト

`install` はシステムユーザー `remoru` を作る。シェル・git・Claude CLI はこのユーザーで動く。

| パス | 中身 | 権限 |
|---|---|---|
| `/var/lib/remoru/` | データディレクトリ | 0750 |
| `/var/lib/remoru/remoru.redb` | DB | 0600 |
| `/var/lib/remoru/token` | ペアリングトークン | 0600 |
| `/var/lib/remoru/credentials/opencode.json` | OpenCode の API キー | 0600 |
| `/var/lib/remoru/credentials/claude-code.json` | Claude Code の OAuth トークン | 0600 |
| `/var/lib/remoru/repos/` | リポジトリの既定保存先 | 0750 |
| `/etc/systemd/system/remoru.service` | unit。`ExecStart=remoru host serve`、`Restart=on-failure` | — |

- 待ち受けは `0.0.0.0:4649`。WebSocket は `/remoru`、それ以外のパスは Web の配信
- 環境変数は次の3つだけ。`install` で `--port` / `--data-dir` を指定したら、unit の環境変数に書く

| 変数 | 既定 |
|---|---|
| `REMORU_PORT` | `4649` |
| `REMORU_DATA_DIR` | `/var/lib/remoru` |
| `REMORU_LOG_LEVEL` | `info` |

### exe

`config.toml`（0600）。Windows は `%APPDATA%\remoru\`、Linux は `~/.config/remoru/`。

```toml
[[hosts]]            # 接続先ごとに1つ
name = "dev-server-01"
address = "dev-server-01:4649"
token = "…"

[ui]
language = "ja"      # ja / en
theme = "system"     # light / dark / system
font_size = "normal" # small / normal / large
send_key = "enter"   # enter / ctrl-enter / shift-enter
sidebar_width = 264
file_pane_width = 400
```

### Web

- localStorage に `remoru.token`・`remoru.ui`・`remoru.hosts`（他のホストのリンク）を置く。「記憶しない」を選んだら sessionStorage に置く
- トークン付きリンク `…/#t=<token>` を開いたら、トークンを保存して `history.replaceState` で `#` 以降を消す

## CLI

| コマンド | 動作 |
|---|---|
| `remoru host install [--port] [--data-dir] [--repos-root] [--no-serve] [--no-wsl-task]` | 下の「導入」の手順を行う |
| `remoru host serve` | 本体。systemd から起動する |
| `remoru host token --show / --reissue / --revoke` | トークンの表示・再発行・失効 |
| `remoru host token --link` | トークン付きの Web リンクを出す。人に送らないよう添える |
| `remoru host dump [--out FILE]` | DB 全体を JSON Lines に出す。稼働中でも使える |
| `remoru host export` | スレッドごとに人が読める形で出す |
| `remoru host verify` | DB の整合性（参照切れ・チャンク数・壊れた JSON）を調べる |

## 導入

### `install` がすること

1. 環境を調べる。次の場合は中断して直し方を出す

   | 状態 | 案内 |
   |---|---|
   | systemd がない | systemd のある Linux で動かす |
   | WSL2 で systemd が無効 | `/etc/wsl.conf` に `[boot]` `systemd=true` を書き、`wsl --shutdown` |
   | WSL1 | `wsl --set-version <ディストロ> 2` |
   | 権限が足りない | 管理者で実行し直す |
   | `--data-dir` / `--repos-root` が `/mnt/*` | WSL2 の ext4 上を指定する |

2. システムユーザー・データディレクトリ・unit を作り、`systemctl enable --now` する
3. トークンを発行して表示する
4. `tailscale` があれば `tailscale serve --bg 4649` を実行する。ない・未ログインなら、コマンドを表示するだけにする
5. WSL2 なら、`schtasks.exe` で Windows のタスク「Remoru Host (WSL)」を登録する。ログオン時に `wsl.exe -d <ディストロ> --exec /bin/sleep infinity` をウィンドウなしで動かし、WSL2 を起こして止めない。登録に失敗しても常駐は続け、手で登録するコマンドを出す
6. Web リンク `https://<マシン名>.<tailnet>.ts.net/` を表示する。WSL2 なら「Windows のスリープ中は止まる」と添える

- WSL2 の判定：`/proc/sys/fs/binfmt_misc/WSLInterop` か `WSL_DISTRO_NAME` があれば WSL2。PID 1 が systemd でなければ systemd 無効
- WSL2 では Tailscale を WSL2 の中に入れる

### 手順書

1. （WSL2 のみ）systemd を有効にし、WSL2 の中に Tailscale を入れてログインする
2. （初回のみ）Tailscale の管理画面で MagicDNS と HTTPS 証明書を有効にする
3. `remoru` を置いて `sudo remoru host install` を実行し、トークンと Web リンクを控える
4. exe なら `remoru-client` を起動してアドレスとトークンを入れる。Web ならリンクを開いてトークンを入れる（`token --link` のリンクなら不要）
5. AI にサインインする
6. 常に使うなら、Windows の電源設定でスリープを切る（WSL2 のみ）

## 障害時の動き

| 起きたこと | クライアント | ホスト |
|---|---|---|
| 通信が切れた | 切断バナーを出し、送信を止め、自動で再接続する。下書きは残す | 実行と保存を続ける。再接続したら続きを送る |
| ホストが再起動した | 再接続し、スレッドを読み直す | systemd が起動し、DB から状態を戻す |
| WSL2 で Windows がスリープ・ログオフ | 戻るまで「切断」のまま再接続を続ける | WSL2 ごと止まる。ログオンで戻る。止まっていた実行は「中断」として残す |
| ハーネスが異常終了 | エラーを出す。Claude なら OpenCode への切替を案内 | 途中までを保存する。自動で再起動しない |
| シェルが終わらない | 出力を見ながら中断できる | 出力の保持を続ける |

## 運用

- バックアップは `remoru host dump` を手で実行する。DB ファイルを直接コピーするのはサービスを止めているときだけ
