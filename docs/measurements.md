# 目標の測定

`docs/design/README.md`「目標」と `01_requirements.md`「非機能」の値を測った記録。

| 項目 | 目標 | 測った値 | 日付 | 状態 |
|---|---|---|---|---|
| Web の配信サイズ | gzip 後 500KB 以下 | 56.9KB（`web/dist` の全ファイルを `gzip -9` した合計。JS 45.4KB・CSS 7.3KB・HTML 4.2KB） | 2026-12-05 | 満たす |
| ホストの idle 時のメモリ | 実メモリ 50MB 以下 | 19.8MB（Go 版。配布と同じ `CGO_ENABLED=0`・Web を埋め込んだビルド、空の DB、起動して 35 秒後の VmRSS）。Rust 版は 9.6MB（2026-12-05） | 2026-12-13 | 満たす（履歴のある DB でも測る） |
| exe のメモリ | チャットとファイル編集を開いて 80MB 以下 | exe を出す版で測る。参考（Rust 版の exe）：Windows 32.0MB（ワーキング セット。プライベート ワーキング セットは 9.5MB。Windows 11 で `2d18049` の exe を起動し、WSL2 のホストに自動接続して 40 秒後。リポジトリ・スレッドなし）。Linux 33.0MB（WSLg で同じ条件の VmRSS、2026-12-05） | 2026-12-06 | 後の版 |
| 再接続 | 通信が戻ってから 30 秒以内 | Web 1.2 秒・1.2 秒（VM のホストで `sudo tailscale down`、切断のバナーが出てからさらに 30 秒待って `up`。Go 版のホスト）。参考（Rust 版のホスト）：通信断をまねた条件で exe 13.5 秒・6.5 秒、Web 4.8 秒（切断が最後まで届かない、いちばん悪い条件）。ホストを止めて起動し直す条件では exe 9.9 秒・5.0 秒、Web 10.0 秒・5.0 秒 | 2026-12-13 | 満たす |
| 導入から初回接続 | 10 分以内・手順書 1 ページ | 2 分 41 秒（まっさらな Ubuntu 24.04 の VM。うち Tailscale のログインの承認待ち 87 秒。手順書は `docs/setup.md` の 1 ページ） | 2026-12-13 | 満たす |

## 測り方

### Web の配信サイズ

```sh
(cd web && npm ci && npm run build)
cd web/dist && for f in $(find . -type f); do gzip -9 -c "$f" | wc -c; done | paste -sd+ | bc
```

### ホストの idle 時のメモリ

```sh
(cd web && npm ci && npm run build)
CGO_ENABLED=0 go build -trimpath -ldflags "-s -w" -o /tmp/remoru ./host/cmd/remoru
mkdir -m 700 /tmp/remoru-mem
REMORU_DATA_DIR=/tmp/remoru-mem REMORU_PORT=4793 timeout 45 /tmp/remoru host serve &
sleep 35; grep VmRSS /proc/$(pgrep -x remoru)/status
```

測った環境：WSL2（Linux 6.18）、x86_64。

### exe のメモリ（Rust 版の参考値の測り方。コードは `v0.1.0-rc.2` のタグにある）

手元の `config.toml` に触れないよう、`XDG_CONFIG_HOME` を一時ディレクトリに向ける。

```sh
cargo build --release -p remoru-host -p remoru-client
T=$(mktemp -d); mkdir -p $T/cfg/remoru; mkdir -m 700 $T/data
REMORU_DATA_DIR=$T/data REMORU_PORT=4794 timeout 100 target/release/remoru-host host serve &
sleep 3
printf '[[hosts]]\nname = "local"\naddress = "127.0.0.1:4794"\ntoken = "%s"\n\n[ui]\nlast_host = "local"\n' "$(cat $T/data/token)" > $T/cfg/remoru/config.toml
XDG_CONFIG_HOME=$T/cfg timeout 60 target/release/remoru-client &
sleep 40; grep VmRSS /proc/$(pgrep -x remoru-client)/status
```

### exe のメモリ（Rust 版の Windows の参考値の測り方）

WSL2 で release ビルドのホストを `127.0.0.1` で起動し（Windows から WSL2 の localhost に届く）、Windows の `%APPDATA%\remoru\config.toml` を一時的にそのホストへの接続先に差し替えて exe を起動した。40 秒後に PowerShell で `WorkingSet64`・`PrivateMemorySize64` と、性能カウンタ `Process\Working Set - Private`（タスクマネージャーの「メモリ（アクティブなプライベート ワーキング セット）」）を読んだ。設定ファイルは測った後に元へ戻し、ハッシュが同じことを確かめた。

### 配布のワークフロー

2026-12-05 に main で `workflow_dispatch` を実行し、3 つの成果物ができることを確かめた（Rust 版。host-linux 5.1MB・client-linux 18.9MB・client-windows 14.9MB。いずれも zip 化された artifact の大きさ）。リリースの作成は意図どおり飛ばされた。Go 版に切り替えてからは成果物は host-linux だけになる。

### install の実機での確認

2026-12-13 に、Ubuntu 24.04 のクラウドイメージの VM（QEMU）で、main の Release の成果物（`16a9063`）を使って確かめた（Tailscale なし）。

- `sudo remoru host install` が 1 秒かからずに終わり、サービスが起動する。データディレクトリ 0700・DB とトークン 0600・リポジトリ置き場 0755、所有者は実行者
- 同じ指定の再実行ではサービスを再起動しない。`--port` を変えると unit を書き換えて再起動する
- 稼働中に別の `--repos-root` を指定すると、何も作らずに止まる
- 稼働中に `dump`・`verify` が動く
- 手順書のとおりホームで展開すると `~/remoru` がリポジトリ置き場とぶつかって止まったので、手順書を `/tmp` で展開する形に直し、エラーに直し方を添えた

### 再接続（参考値の測り方。Rust 版のホスト）

Tailscale を使わず、同じ機械（WSL2）の上で測った。ホストを止めると接続がすぐ切れるので、つなぎ直す間隔が上限の 10 秒まで伸びた状態から、ホストが戻ってからの時間を見る。Tailscale を切る条件と違い、届かない相手への試行が止まる時間（最大 10 秒）は含まない。

1. release ビルドのホストを `timeout 25 … host serve` で起動し、exe（Linux 版を WSLg で）か Web（ヘッドレスの Chromium でトークン付きのリンクを開く）でつなぐ
2. ホストが止まってから 45 秒か 70 秒待ち、同じデータディレクトリ・ポートでホストを起動し直す
3. 待ち受けが戻った時刻（`curl` が通った時刻）から、ホストのログに「クライアント接続を認証しました」が出るまでの時間を測る

結果が 5 秒と 10 秒に分かれるのは、ホストが戻ったのが次の試行の何秒前だったかによる（間隔は 10 秒）。

### 再接続（通信断をまねた参考値）

sudo を使わずに測るため、ホストとクライアントの間に自前の TCP の中継を挟んだ。「切れている」間、中継は届いたデータを捨て、新しい接続は受けるが中継しない（戻っても中継しないので、遅いほうに倒れる）。切れている間にホストが閉じた接続は、戻ったときにクライアント側も閉じる。

1. ホスト・中継・クライアント（exe は Linux 版を WSLg で、Web はヘッドレスの Chromium）を起動してつなぐ
2. 中継を 120 秒か 90 秒「切れている」状態にする。この間に、ホストは pong が 2 回返らないことで接続を切る。exe は 70 秒何も届かないことで切断とみなし、つなぎ直しの試行を 10 秒で打ち切りながら待つ
3. 中継を戻した時刻から、ホストのログに「クライアント接続を認証しました」が出るまでの時間を測る

結果：exe 13.5 秒（120 秒切った）・6.5 秒（90 秒切った）、Web 1.1 秒（120 秒切った）。

**Web の生存の判定**：はじめに測った Web の 1.1 秒は楽観的な値だった。Web はホストの ping（WebSocket の ping フレーム）を JavaScript から見られず、通信断に自分で気づく仕組みが無かった。中継が「切れている間にホストが閉じたこと」を戻った瞬間に伝えたので、すぐつなぎ直せただけだった。実際の通信断では、ホストの切断（FIN）がいつ届くかは TCP の再送しだいで、再送をあきらめた後だと Web はずっと気づかない。

そこで、ホストが `host.status` を 25 秒ごとに送り、Web はつながった後 60 秒何も届かなければ切断とみなすようにした。直した後、中継が「切れている間の切断を、戻っても伝えない」いちばん悪い条件（120 秒切った）で測り直し、Web は戻してから 4.8 秒でつながった。

### 導入から初回接続・再接続（2026-12-13）

`docs/measuring.md` の手順で、手元（Arch Linux）の QEMU に Ubuntu 24.04 のクラウドイメージの VM（2 CPU・4GB）を作って測った。配布物は main の Release の成果物（`5047be5`）。コマンドは VM へ SSH で流し、Web は手元のヘッドレスの Chromium で開いて、接続状態の表示（`[data-role=conn-status]`・切断のバナー）を 0.1 秒ごとに見て時刻を記録した。人が手で打つ場合は、打つ時間がこれに足される。

導入から初回接続（配布物を VM に送ってから、Web が「接続中」になるまで）：

| 手順 | 時間 |
|---|---|
| 配布物を VM に送る | 0.4 秒 |
| Tailscale を入れる（`install.sh`） | 23.4 秒 |
| `sudo tailscale up` がログインの URL を出す | 4.3 秒 |
| ログインの承認（人の操作。やり取りの待ちを含む） | 87.1 秒 |
| 展開・配置・`sudo remoru host install` | 7.3 秒 |
| `install` の終わりから Web のリンクを開くまで | 35.2 秒 |
| リンクを開いてから「接続中」まで | 3.3 秒 |
| 合計 | 2 分 41 秒 |

- MagicDNS と HTTPS 証明書は前から有効だった（手順書の 2 は確かめるだけ）
- `install` は `tailscale serve --bg 4649` まで行い、`https://remoru-test.<tailnet>.ts.net/#t=…` のリンクを出した。トークンを入れずにそのままつながった
- 「足りないもの」として pi・opencode・claude が無いことが出た（入れずに続けた。AI の会話はサインインが要る表示になる）
- 手順書で迷ったところは無かった

再接続：VM で `sudo tailscale down` → 切断のバナーが出てから 30 秒待つ → `sudo tailscale up` を 2 回行った。

| 回 | down からバナーまで | up からつながるまで |
|---|---|---|
| 1 | 36.4 秒 | 1.2 秒 |
| 2 | 55.0 秒 | 1.2 秒 |

戻してからが速いのは、届かない相手への試行が待っている途中で Tailscale が戻り、その試行がそのままつながったためと考えられる。間隔の切れ目で戻った場合でも、最大 10 秒の間隔＋接続の時間で収まる見込み（`docs/measuring.md` の B の「見込み」）。ブラウザのコンソールにエラーは出なかった。

### まだ測っていないもの

- **exe のメモリ**：exe を出す版で、Windows でホストにつなぎ、チャットとファイル編集を開いた状態で測る
