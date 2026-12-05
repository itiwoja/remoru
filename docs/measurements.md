# 目標の測定

`docs/design/README.md`「目標」と `01_requirements.md`「非機能」の値を測った記録。

| 項目 | 目標 | 測った値 | 日付 | 状態 |
|---|---|---|---|---|
| Web の配信サイズ | gzip 後 500KB 以下 | 56.9KB（`web/dist` の全ファイルを `gzip -9` した合計。JS 45.4KB・CSS 7.3KB・HTML 4.2KB） | 2026-12-05 | 満たす |
| ホストの idle 時のメモリ | 実メモリ 50MB 以下 | 9.6MB（release ビルド、空の DB、起動して 35 秒後の VmRSS） | 2026-12-05 | 満たす（履歴のある DB でも測る） |
| exe のメモリ | チャットとファイル編集を開いて 80MB 以下 | 未測定 | | |
| 再接続 | 通信が戻ってから 30 秒以内 | 未測定 | | |
| 導入から初回接続 | 10 分以内・手順書 1 ページ | 未測定（手順書は `docs/setup.md` の 1 ページ） | | |

## 測り方

### Web の配信サイズ

```sh
(cd web && npm ci && npm run build)
cd web/dist && for f in $(find . -type f); do gzip -9 -c "$f" | wc -c; done | paste -sd+ | bc
```

### ホストの idle 時のメモリ

```sh
cargo build -p remoru-host --release
mkdir -m 700 /tmp/remoru-mem
REMORU_DATA_DIR=/tmp/remoru-mem REMORU_PORT=4793 timeout 45 target/release/remoru-host host serve &
sleep 35; grep VmRSS /proc/$(pgrep -x remoru-host)/status
```

測った環境：WSL2（Linux 6.18）、x86_64。

### まだ測っていないもの

- **exe のメモリ**：Windows でホストにつなぎ、チャットとファイル編集を開いた状態で、タスクマネージャーの「メモリ（アクティブなプライベート ワーキング セット）」を見る
- **再接続**：つないだ状態でホストの Tailscale を `sudo tailscale down` → `up` し、戻してから exe と Web の切断バナーが消えるまでの時間を測る
- **導入から初回接続**：まっさらな WSL2（または Linux）で `docs/setup.md` の 1〜5 を通し、Releases のファイルを取ってきてから exe で初めてつながるまでの時間を測る
