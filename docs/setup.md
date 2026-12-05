# Remoru の導入

自宅などのホスト（Linux か WSL2）に Remoru を入れ、exe か Web から Tailscale 経由でつなぐまでの手順です。

用意するもの：

- ホスト：systemd のある Linux、または WSL2（Windows 10 21H2 以降 / 11）。x86_64、glibc 2.35 以降（Ubuntu 22.04 以降など）
- クライアントの端末：Windows か Linux（exe。Linux は x86_64・glibc 2.35 以降）、またはデスクトップのブラウザ（Web）
- ホストとクライアントの両方が入った Tailscale のネットワーク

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

GitHub Releases から `remoru-<版>-x86_64-linux.tar.gz` を取ってきて、展開します（`<版>` は取ってきたファイルの版に置き換えます。`remoru-client-…` とは別のファイルです）。

```sh
tar xzf remoru-<版>-x86_64-linux.tar.gz
sudo install -m 0755 remoru /usr/local/bin/remoru
sudo remoru host install
```

`install` は普段使うユーザーから `sudo` で実行します（root で直接ログインして実行すると止まります）。データとサービスはそのユーザーのものになり、シェル・git・AI もそのユーザーの権限と設定で動きます。

終わると、**トークン**と **Web のリンク**が表示されます。控えておいてください。トークンは人に送らないでください。

環境に足りないものがあると、直し方を出して止まります。直してからもう一度実行してください（何度実行しても壊れません）。AI の CLI（`pi`・`opencode`・`claude`）が見つからないときは、入れ方を表示して続けます。

おもなオプション：

| オプション | 意味 |
|---|---|
| `--port <番号>` | 待ち受けるポート（既定 4649） |
| `--data-dir <パス>` | データの置き場（既定 `~/.local/share/remoru`） |
| `--repos-root <パス>` | リポジトリの置き場（既定 `~/remoru/repos`） |
| `--no-serve` | `tailscale serve` をしない（サービスは起動する） |
| `--no-wsl-task` | WSL2 で Windows のタスクを登録しない |

WSL2 のデータとリポジトリは、`/mnt/c` などの Windows のドライブではなく、WSL2 の中（`~` の下）に置きます。

## 4. クライアントからつなぐ

- **exe**：Releases から `remoru-client-<版>-x86_64-windows.zip`（Windows）か `remoru-client-<版>-x86_64-linux.tar.gz`（Linux）を取ってきて、`remoru-client` を起動します。アドレス（例：`my-host:4649`）とトークンを入れて接続します
- **Web**：3 で表示されたリンクを開きます。このリンクにはトークンが入っているので、そのままつながります。トークンの入っていないアドレスを開いたときは、トークンを入れます（トークン付きのリンクは `remoru host token --link` でいつでも出せます）

## 5. AI にサインインする

ホストで既にログインしている CLI（`pi`・`opencode`・`claude`）は、そのまま使えます。まだなら、クライアントの設定の「拡張」タブから AI のサインインを開いてログインします。

## 6. （WSL2 のみ）常に使うなら、Windows のスリープを切る

WSL2 のホストは、Windows がスリープ・休止・ログオフしている間は止まります（クライアントは「切断」と表示し、戻れば自動でつなぎ直します）。常に使うなら、Windows の電源設定でスリープを「なし」にします。

## 困ったとき

| したいこと | コマンド |
|---|---|
| ログを見る | `journalctl -u remoru` |
| 動いているか見る | `systemctl status remoru` |
| トークンを表示する | `remoru host token --show` |
| トークンを作り直す（前のものは使えなくなる） | `remoru host token --reissue` |
| トークン付きの Web リンクを出す | `remoru host token --link` |
| バックアップを取る | `remoru host dump --out backup.jsonl`（動かしたままで取れる） |
| データが壊れていないか調べる | `remoru host verify` |

`--data-dir` や `--port` を変えて導入したときは、上のコマンドにも同じ値を `REMORU_DATA_DIR=… REMORU_PORT=…` で付けて実行します。
