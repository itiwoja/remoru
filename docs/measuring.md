# 実機での計測の手順（#26）

`docs/measurements.md` で「未測定」になっているものを、実機で測る手順です。exe のメモリは exe を出す版で測るので、ここには含めません。測った値は最後の「記録する欄」に書き、`docs/measurements.md` の表に移します。

| 順 | 項目 | 目標 | 使うもの | かかる時間の目安 |
|---|---|---|---|---|
| A | 導入から初回接続 | 10 分以内・手順書 1 ページ | 新しい WSL2 のディストリ（または素の Linux）、ブラウザ | 30 分 |
| B | 再接続 | 通信が戻ってから 30 秒以内 | A のホスト、ブラウザ | 10 分 |

A で作ったホストを B でもそのまま使うので、この順に進めます。ストップウォッチ（スマホで十分）を用意します。

## 0. 準備

### 0-1. 配布物を手に入れる

まだ Releases に版が無いので、Actions の成果物を使います。

1. ブラウザで GitHub の `Actions` → `Release` を開き、`Run workflow`（main）を押す。数分で終わる
2. 終わった実行の `Artifacts` から `host-linux` を Windows に落とし、展開する
   - 中身：`remoru-<短いSHA>-x86_64-linux.tar.gz`
3. `C:\remoru-test\` に置く（A の WSL2 から `/mnt/c/remoru-test/` で見える）

2・3 は、いまの WSL2 から `gh` でもできます（`<実行の番号>` は Actions の実行の URL の末尾の数字）。

```sh
gh run download <実行の番号> -n host-linux -D /tmp/remoru-art
mkdir -p /mnt/c/remoru-test && cp /tmp/remoru-art/*/* /mnt/c/remoru-test/
```

`v0.1.0-rc.1` のようなタグを打つと、下書きのリリースにも同じファイルが載ります。手順書どおり「Releases から取る」ところまで試したいときはそちらでも構いません。

### 0-2. いまの WSL2 のホストを止める（WSL2 で測るとき）

WSL2 のディストリは、どれも同じネットワークを共有します。いまのディストリで `tailscaled` や `remoru` が動いていると、新しいディストリの Tailscale とポート 4649 がぶつかります。いまのディストリで、動いているかを見てから止めます（終わったら 4 で戻します）。

```sh
systemctl is-active tailscaled remoru
```

`active` と出たものだけを止めます。`stop` ではなく `disable --now` にして、テストの途中で WSL2 が起動し直しても勝手に動き出さないようにします。

```sh
sudo systemctl disable --now tailscaled          # tailscaled が active のとき
sudo systemctl disable --now remoru              # remoru が active のとき
systemctl is-active tailscaled remoru            # どちらも active でなければよい
```

止めている間は、いまのディストリに Tailscale 経由で入れません。

### 0-3. まっさらな WSL2 のディストリを作る

Windows の PowerShell で実行します。

```powershell
wsl --update
wsl --install -d Ubuntu-24.04 --name remoru-test
```

ユーザー名とパスワードを決めたら、そのディストリのシェルに入った状態で A を始めます。あとで入り直すときは `wsl -d remoru-test` です。

素の Linux で測るときは、OS を入れ直した直後の機械（または新しい VM）を使い、0-2・0-3 は飛ばします。

## A. 導入から初回接続（目標 10 分以内）

`docs/setup.md` を**上から順に、書いてあることだけで**進めます。手順書で迷ったところ・足りなかったところは、時間とは別に書き留めます（手順書を直す材料になります）。

1. ストップウォッチを始める
2. `docs/setup.md` の 1〜4 を行う。3 の「GitHub Releases から取ってくる」は、0-1 で置いたファイルを使う

   ```sh
   cp /mnt/c/remoru-test/remoru-*-x86_64-linux.tar.gz ~
   ```

   2 の MagicDNS・HTTPS は、すでに有効なら確かめるだけでよい

   WSL2 では、`docs/setup.md` から次の 3 か所だけ外れます。外れたこととして書き留めます。

   - **1 の `wsl --shutdown` は打たない**。いまのディストリ（ほかの作業や Claude Code のセッション）まで止まる。代わりに PowerShell で `wsl --terminate remoru-test` を実行し、`wsl -d remoru-test` で開き直す。これで `/etc/wsl.conf` が効く
   - **1 の systemd が最初から有効なら、`/etc/wsl.conf` の書き換えと開き直しは飛ばす**。`cat /etc/wsl.conf` に `systemd=true` があれば有効（いまの Ubuntu-24.04 は多くがそう）
   - **Tailscale の端末名を確かめる**。WSL2 のディストリは Windows のコンピューター名を使うので、前のディストリと同じ名前で登録され、後ろに `-1` などが付くことがある。`sudo tailscale up` のあと `tailscale status` で自分の名前を見る。`install` が表示するアドレスもその名前になる
3. Windows のブラウザで、`install` が表示した Web のリンクを開く
4. Web の画面がホストにつながった（スレッドの一覧が開いた）ところでストップウォッチを止める

次も記録します。

- 合計の時間と、そのうち待っていた時間（WSL2 の開き直し、`apt`、Tailscale のログインなど）
- `install` が出した「足りないもの」と、その直し方で直ったか
- Web のリンクでトークンを入れずにそのままつながったか

10 分を超えたら、どの手順に時間がかかったかを書いておきます。手順書を短くする材料にします。

## B. 再接続（目標 30 秒以内）

**ホストの Tailscale は、ホストの手元（Windows の WSL2 のウィンドウ）で操作します。** Tailscale 経由の SSH で操作すると、切った時点で自分も締め出されます。

1. ブラウザで Web のリンクを開き、チャットの画面を開いておく
2. ホストで Tailscale を切る

   ```sh
   sudo tailscale down
   ```

3. Web に「切断」のバナーが出るまで待つ（何も届かなくなってから切断とみなすまで、最大 60 秒ほどかかる）。出るまでの時間も控える
4. バナーが出てから **さらに 30 秒**待つ（つなぎ直す間隔が 1→2→4→8→10 秒と伸び、最大の 10 秒に達した状態にする。これがいちばん遅くなる場合）。この間ブラウザのタブを前に出したままにする（タブを切り替えて戻すと、その場でつなぎ直してしまう）
5. ストップウォッチを始めると同時に、ホストで Tailscale を戻す

   ```sh
   sudo tailscale up
   ```

6. バナーが消えて、チャットの履歴が元どおりに見えたところで止める

2 回測り、遅いほうを記録します。

**見込み**：つなぎ直す間隔は最大 10 秒で、1 回の試行は 10 秒で打ち切ります。4 の条件だと、戻ってから最大で約 10 秒（試行の途中で戻ったときは約 20 秒）＋接続にかかる時間でつながる見込みです。さらに、ブラウザが通信の復帰（`online`）を知らせたときや、タブを前に出したときにすぐつなぎ直します。30 秒を超えたら、値をそのまま記録してください。

## 4. 片付け

1. Windows の PowerShell で、テスト用のディストリを消す

   ```powershell
   wsl --unregister remoru-test
   ```

2. Tailscale の管理画面の `Machines` から、テスト用のディストリの端末を消す（A の `tailscale status` で見た名前のもの。いまのディストリと取り違えない）
3. 0-2 で止めたものを、いまのディストリで戻す（止めたものだけ）

   ```sh
   sudo systemctl enable --now tailscaled           # 0-2 で止めたとき
   sudo systemctl enable --now remoru               # 0-2 で止めたとき
   systemctl is-active tailscaled remoru
   ```

4. Windows のタスク スケジューラに `Remoru Host (WSL)` が残っていて、テスト用のディストリを指していたら消す（`install` が WSL2 で登録するタスク）

## 記録する欄

測ったら、ここを埋めて渡してください。`docs/measurements.md` の表への反映はこちらでやります。

```text
測った日：
ホスト：WSL2（Windows の版：          ） / 素の Linux（ディストリ：          ）
ブラウザ：
配布物：Actions の実行（短い SHA：       ） / Releases（版：       ）

A. 導入から初回接続
  合計：   分   秒（うち待ち時間：   分）
  手順書で迷った・足りなかったところ：
  install が出した「足りないもの」：
  Web のリンクでそのままつながったか：はい / いいえ

B. 再接続（戻してから、バナーが消えるまで）
  切断のバナーが出るまで：   秒
  1 回目    秒 / 2 回目    秒
```
