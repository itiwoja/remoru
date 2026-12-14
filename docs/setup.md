# Remoru の導入

自宅などのホスト（Linux か WSL2）に Remoru を入れ、Web から Tailscale 経由でつなぐまでの手順です。

用意するもの：

- ホスト：systemd のある Linux、または WSL2（Windows 10 21H2 以降 / 11）。x86_64（静的にリンクしたファイルなので、ディストリの版は問いません）
- クライアントの端末：デスクトップのブラウザ（Web）
- ホストとブラウザの端末の両方が入った Tailscale のネットワーク

## 1. （WSL2 のみ）systemd を有効にし、WSL2 の中に Tailscale を入れる

WSL2 の中で `/etc/wsl.conf` に次を書きます。

```ini
[boot]
systemd=true
```

Windows の PowerShell で `wsl --shutdown` を実行し、WSL2 を開き直します。

そのあと、WSL2 の中に Tailscale を入れてログインします（Windows 側の Tailscale とは別に入れます）。

```sh
curl -fsSL https://tailscale.com/install.sh | sh
sudo tailscale up
```

素の Linux でも、Tailscale が入っていなければ同じように入れてログインします。

## 2. （初回のみ）Tailscale の管理画面で MagicDNS と HTTPS 証明書を有効にする

Tailscale の管理画面の DNS の設定で、MagicDNS と HTTPS Certificates を有効にします。Web で通知とコピーを使うには HTTPS が要ります。

## 3. `remoru` を置いて `sudo remoru host install` を実行する

GitHub Releases から `remoru-<版>-x86_64-linux.tar.gz` を取ってきて、展開します（`<版>` は取ってきたファイルの版に置き換えます）。

```sh
tar xzf remoru-<版>-x86_64-linux.tar.gz -C /tmp
sudo install -m 0755 /tmp/remoru /usr/local/bin/remoru
sudo remoru host install
```

展開は `/tmp` で行います。ホームで展開すると `~/remoru` というファイルができ、リポジトリの置き場（`~/remoru/repos`）とぶつかります。

`install` は普段使うユーザーから `sudo` で実行します（root で直接ログインして実行すると止まります）。データとサービスはそのユーザーのものになり、シェル・git・AI もそのユーザーの権限と設定で動きます。

終わると、**トークン**と **Web のリンク**が表示されます。控えておいてください。トークンは人に送らないでください。

環境に足りないものがあると、直し方を出して止まります。直してからもう一度実行してください（何度実行しても壊れません）。AI の CLI（`pi`）が見つからないときは、入れ方を表示して続けます。

おもなオプション：

| オプション | 意味 |
|---|---|
| `--port <番号>` | 待ち受けるポート（既定 4649） |
| `--data-dir <パス>` | データの置き場（既定 `~/.local/share/remoru`） |
| `--repos-root <パス>` | リポジトリの置き場（既定 `~/remoru/repos`） |
| `--no-serve` | `tailscale serve` をしない（サービスは起動する） |
| `--serve-port <番号>` | `tailscale serve` で公開する HTTPS のポート（既定 443）。待ち受けるポートとは別の番号にする |
| `--no-wsl-task` | WSL2 で Windows のタスクを登録しない |

WSL2 のデータとリポジトリは、`/mnt/c` などの Windows のドライブではなく、WSL2 の中（`~` の下）に置きます。

## 4. Web からつなぐ

3 で表示されたリンクをブラウザで開きます。このリンクにはトークンが入っているので、そのままつながります。トークンの入っていないアドレスを開いたときは、トークンを入れます（トークン付きのリンクは `remoru host token --link` でいつでも出せます）。

### Android から開く（任意）

Android アプリ（APK）は、ホストの Web をアプリの中で開くだけのものです。端末に Tailscale のアプリを入れ、ホストと同じ tailnet にログインしておきます。APK を入れて起動し、3 で表示されたリンク（`https://<マシン名>.<tailnet>.ts.net/#t=…`）を「接続先」に貼って「開く」を押します。接続先はあとからランチャーのアイコンの長押しの「接続先を変える」で変えられます。画面はタブレットか横向き向けです（スマートフォンの縦向きの幅には合わせていません）。

APK は GitHub Releases の `remoru-<版>.apk` を端末で開いて入れます。入れたあとは、新しい版が出るとアプリが「新しい版があります」と知らせるので、「更新」を押します（初めてのときは「この提供元のアプリを許可」を求められます）。ホストを更新したときは、開いている画面がつなぎ直したあとに自動で新しい Web に読み直されます（送っていない入力や保存していないファイルがあるあいだは待ちます）。

## 5. AI のプロバイダーを登録する

Web の設定（左のレールの歯車）の「プロバイダー」タブで、API キーを登録します。Ollama などの接続先は「カスタムのプロバイダーを追加」から登録します。キーはホストの Pi の設定（`~/.pi/agent`）に保存されます。

ChatGPT Plus/Pro（OpenAI Codex）や GitHub Copilot などのサブスクリプションは、同じタブの「ログイン」から使えます。表示されたページを開いてデバイスコードを入れるか、ログインのあとに開いたページの URL を貼ります。ホストには `node` が要ります（Pi を入れていれば入っています）。

Claude Code も使えます。ホストに `claude` を入れ、ホストで `claude auth login` を済ませておくと、入力欄のモデルの欄の「Claude Code」の下にモデルが出ます。ログインは Web からはできません。

Antigravity も同じです。ホストに `agy` を入れ、ホストで `agy` を起動してログインしておくと、「Antigravity」の下にモデルが出ます。

## 6. （WSL2 のみ）常に使うなら、Windows のスリープを切る

WSL2 のホストは、Windows がスリープ・休止・ログオフしている間は止まります（クライアントは「切断」と表示し、戻れば自動でつなぎ直します）。常に使うなら、Windows の電源設定でスリープを「なし」にします。

## 困ったとき

| したいこと | コマンド |
|---|---|
| ログを見る | `sudo journalctl -u remoru` |
| 動いているか見る | `systemctl status remoru` |
| トークンを表示する | `remoru host token --show` |
| トークンを作り直す（前のものは使えなくなる） | `remoru host token --reissue` |
| トークン付きの Web リンクを出す | `remoru host token --link` |
| バックアップを取る | `remoru host dump --out backup.db`（動かしたままで取れる） |
| スレッドを人が読める形で書き出す | `remoru host export --out remoru-export` |
| データが壊れていないか調べる | `remoru host verify` |

Tailscale の HTTPS の 443 番をすでに別のサービスに使っていると、`install` はその設定を上書きせず、`tailscale serve` をしないで続けます。表示された `--serve-port`（例：`sudo remoru host install --serve-port 8443`）でやり直すと、そのポートで公開し、Web のリンクも `https://<マシン名>.<tailnet>.ts.net:8443/` になります。いまの公開の設定は `tailscale serve status` で見られます。

バックアップから戻すときは、`sudo systemctl stop remoru` で止めてから `~/.local/share/remoru/remoru.db` を置き換え、横の `remoru.db-wal`・`remoru.db-shm` を消して `sudo systemctl start remoru` します。

`--data-dir` や `--port` を変えて導入したときは、上のコマンドにも同じ値を `REMORU_DATA_DIR=… REMORU_PORT=…` で付けて実行します。
