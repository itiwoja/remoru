# 実機での計測の手順（#26）

`docs/measurements.md` で「未測定」になっているものを、まっさらな Linux の VM で測る手順です。exe のメモリは exe を出す版で測るので、ここには含めません。測った値は最後の「記録する欄」に書き、`docs/measurements.md` の表に移します。

| 順 | 項目 | 目標 | 使うもの | かかる時間の目安 |
|---|---|---|---|---|
| A | 導入から初回接続 | 10 分以内・手順書 1 ページ | 新しい VM（Ubuntu 24.04）、手元のブラウザ | 30 分 |
| B | 再接続 | 通信が戻ってから 30 秒以内 | A の VM、手元のブラウザ | 10 分 |

A で作った VM を B でもそのまま使うので、この順に進めます。ストップウォッチ（スマホで十分）を用意します。

VM は手元の Linux（Arch）の QEMU で動かします。VM の中のホストは systemd・Tailscale を含めて普段のマシンと切り離されるので、手元のマシンには何も入りません。VM へは QEMU のポート転送（`127.0.0.1:2222`）の SSH で入るので、B で VM の Tailscale を切っても締め出されません。

手元のマシンも同じ Tailscale のネットワークに入っていて、MagicDNS が使えること（`tailscale status` で自分が出る）を前提にします。

## 0. 準備

### 0-1. 配布物を手に入れる

まだ Releases に版が無いので、Actions の成果物を使います。

```sh
gh workflow run release.yml --ref main          # 数分で終わる
gh run list --workflow release.yml --limit 1    # 終わったら番号を見る
gh run download <実行の番号> -n host-linux -D ~/remoru-test
ls ~/remoru-test                                # remoru-<短いSHA>-x86_64-linux.tar.gz
```

`v0.1.0-rc.1` のようなタグを打つと、下書きのリリースにも同じファイルが載ります。手順書どおり「Releases から取る」ところまで試したいときはそちらでも構いません。

### 0-2. VM を用意する

QEMU の `qemu-system-x86_64` のほかに、ディスクを作る `qemu-img` を使います。

```sh
sudo pacman -S --needed qemu-img
ls -l /dev/kvm                                  # 読み書きできれば KVM で速く動く
```

作業用のディレクトリに、Ubuntu 24.04 のクラウドイメージと、それを元にした 10GB のディスクを作ります。元のイメージは書き換えないので、測り直すときはディスクを作り直すだけです。

```sh
mkdir -p ~/remoru-vm && cd ~/remoru-vm
curl -fLO https://cloud-images.ubuntu.com/noble/current/noble-server-cloudimg-amd64.img
qemu-img create -f qcow2 -F qcow2 -b noble-server-cloudimg-amd64.img test.qcow2 10G
```

VM の初期設定（ユーザー `tester`・ホスト名 `remoru-test`・SSH の鍵）を cloud-init に渡すファイルを作ります。`~/.ssh/id_ed25519.pub` が無ければ、先に `ssh-keygen -t ed25519` で作ります。

```sh
mkdir -p seed
cat > seed/user-data <<EOF
#cloud-config
hostname: remoru-test
users:
  - name: tester
    groups: [sudo]
    shell: /bin/bash
    sudo: ALL=(ALL) NOPASSWD:ALL
    ssh_authorized_keys:
      - $(cat ~/.ssh/id_ed25519.pub)
EOF
printf 'instance-id: remoru-test-1\nlocal-hostname: remoru-test\n' > seed/meta-data
: > seed/vendor-data
```

設定のファイルを HTTP で渡しながら VM を起動します（VM からは手元のマシンが `10.0.2.2` に見えます）。

```sh
(cd seed && exec python3 -m http.server 8123 --bind 127.0.0.1) & echo $! > http.pid
qemu-system-x86_64 -enable-kvm -cpu host -smp 2 -m 4G \
  -drive file=test.qcow2,if=virtio,format=qcow2 \
  -smbios type=1,serial='ds=nocloud;s=http://10.0.2.2:8123/' \
  -netdev user,id=n0,hostfwd=tcp:127.0.0.1:2222-:22 -device virtio-net-pci,netdev=n0 \
  -display none -serial file:serial.log -daemonize -pidfile qemu.pid
```

1 分ほどで SSH で入れるようになります。入れたら、初期設定が終わるのを待ちます。

```sh
ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -p 2222 tester@127.0.0.1
cloud-init status --wait        # status: done になればよい
```

以下、「VM で」と書いたものはこの SSH の中で、「手元で」と書いたものは手元のマシンで実行します。

## A. 導入から初回接続（目標 10 分以内）

`docs/setup.md` を**上から順に、書いてあることだけで**進めます。手順書で迷ったところ・足りなかったところは、時間とは別に書き留めます（手順書を直す材料になります）。

1. ストップウォッチを始める
2. 手元で、配布物を VM に送る（手順書の「GitHub Releases から取ってくる」の代わり）

   ```sh
   scp -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -P 2222 ~/remoru-test/remoru-*-x86_64-linux.tar.gz tester@127.0.0.1:~
   ```

3. VM で、`docs/setup.md` の 1〜3 を行う
   - 1 は素の Linux なので、Tailscale を入れてログインするだけ（Ubuntu 24.04 のクラウドイメージは systemd が最初から動いている）。`sudo tailscale up` が出す URL を手元のブラウザで開いてログインする
   - 2 の MagicDNS・HTTPS は、すでに有効なら確かめるだけでよい
4. 手元のブラウザで、`install` が表示した Web のリンク（`https://remoru-test.<tailnet>.ts.net/#t=…`）を開く
5. Web の画面がホストにつながった（スレッドの一覧が開いた）ところでストップウォッチを止める

Tailscale の端末名は、前に `remoru-test` を登録したことがあると後ろに `-1` などが付きます。`tailscale status` で自分の名前を見ます。`install` が表示するリンクもその名前になります。

次も記録します。

- 合計の時間と、そのうち待っていた時間（`apt`・Tailscale のログインなど）
- `install` が出した「足りないもの」と、その直し方で直ったか
- Web のリンクでトークンを入れずにそのままつながったか

10 分を超えたら、どの手順に時間がかかったかを書いておきます。手順書を短くする材料にします。

## B. 再接続（目標 30 秒以内）

1. 手元のブラウザで Web のリンクを開き、チャットの画面を開いておく
2. VM で Tailscale を切る

   ```sh
   sudo tailscale down
   ```

3. Web に「切断」のバナーが出るまで待つ（何も届かなくなってから切断とみなすまで、最大 60 秒ほどかかる）。出るまでの時間も控える
4. バナーが出てから **さらに 30 秒**待つ（つなぎ直す間隔が 1→2→4→8→10 秒と伸び、最大の 10 秒に達した状態にする。これがいちばん遅くなる場合）。この間ブラウザのタブを前に出したままにする（タブを切り替えて戻すと、その場でつなぎ直してしまう）
5. ストップウォッチを始めると同時に、VM で Tailscale を戻す

   ```sh
   sudo tailscale up
   ```

6. バナーが消えて、チャットの履歴が元どおりに見えたところで止める

2 回測り、遅いほうを記録します。

**見込み**：つなぎ直す間隔は最大 10 秒で、1 回の試行は 10 秒で打ち切ります。4 の条件だと、戻ってから最大で約 10 秒（試行の途中で戻ったときは約 20 秒）＋接続にかかる時間でつながる見込みです。さらに、ブラウザが通信の復帰（`online`）を知らせたときや、タブを前に出したときにすぐつなぎ直します。30 秒を超えたら、値をそのまま記録してください。

## 4. 片付け

1. VM で、Tailscale からログアウトする（端末の登録が外れる）

   ```sh
   sudo tailscale logout
   ```

2. 手元で、VM と設定を渡した HTTP のサーバーを止め、ディスクを消す

   ```sh
   cd ~/remoru-vm
   kill "$(cat qemu.pid)" "$(cat http.pid)"
   rm test.qcow2 serial.log qemu.pid http.pid
   ```

3. Tailscale の管理画面の `Machines` に `remoru-test` が残っていたら消す

測り直すときは、0-2 の `qemu-img create` から（クラウドイメージは使い回せます）。

## 記録する欄

測ったら、ここを埋めて渡してください。`docs/measurements.md` の表への反映はこちらでやります。

```text
測った日：
ホスト：VM（Ubuntu 24.04 のクラウドイメージ、QEMU、2 CPU・4GB）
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
