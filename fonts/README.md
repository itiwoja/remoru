# 同梱フォント

`docs/design/03_architecture.md`「技術」の方針に従い、すべて SIL Open Font License 1.1（OFL）のフォントを同梱する。
Web（`web/src/styles/style.css` の `@font-face`）が M PLUS の 2 本は WOFF2、ロゴの「る」は TTF を参照し、Vite が `web/dist/assets/` に書き出す（ホストの CSP が外部のフォントを止めるため）。exe を作るときは TTF を使う。WOFF2 は TTF から作ったもので、TTF を差し替えたら作り直す。

## 一覧

| ファイル | フォント名 | 入手元 URL | 取得日 | SHA256 | ライセンス |
|---|---|---|---|---|---|
| `MPLUS2-wght.ttf` | M PLUS 2（可変ウェイト） | https://raw.githubusercontent.com/google/fonts/main/ofl/mplus2/MPLUS2%5Bwght%5D.ttf | 2026-12-04 | `2e4f45c2391355fb03195da4854ffbe85fea49bfdff5cc51020238083af6b75c` | [OFL-MPLUS2.txt](./OFL-MPLUS2.txt) |
| `MPLUS1Code-wght.ttf` | M PLUS 1 Code（可変ウェイト） | https://raw.githubusercontent.com/google/fonts/main/ofl/mplus1code/MPLUS1Code%5Bwght%5D.ttf | 2026-12-04 | `ff68678c5bd7e9d9d6ab6d57e4355aabe30f6b8f8bff9bd59baf6a7807dcfd36` | [OFL-MPLUS1Code.txt](./OFL-MPLUS1Code.txt) |
| `MPLUS2-wght.woff2` | M PLUS 2（`MPLUS2-wght.ttf` を WOFF2 に変換。4.2MB → 1.7MB） | （下の変換コマンド） | 2026-12-15 | `8dd1b3b7c5d5ced08b93b31fa91c730a32a806dbb03640fec68c81537c833c9d` | [OFL-MPLUS2.txt](./OFL-MPLUS2.txt) |
| `MPLUS1Code-wght.woff2` | M PLUS 1 Code（`MPLUS1Code-wght.ttf` を WOFF2 に変換。3.9MB → 1.7MB） | （下の変換コマンド） | 2026-12-15 | `1e76b836d610578691efff0d56a3ca07f668005522bd5b3818f681661dd35409` | [OFL-MPLUS1Code.txt](./OFL-MPLUS1Code.txt) |
| `YujiSyuku-ru.ttf` | Yuji Syuku（「る」1 文字のみ切り出し） | https://raw.githubusercontent.com/google/fonts/main/ofl/yujisyuku/YujiSyuku-Regular.ttf | 2026-12-04 | `85b942ec9bf0a80edaccc80144dcf07f731d579ceda80d3e32ead554b155f7d2`（元ファイル：`82728ebafc8c97391e2dab633414a806f344b8e4e2227d307179f07b548fca61`） | [OFL-YujiSyuku.txt](./OFL-YujiSyuku.txt) |

ライセンス本文の入手元：
- `OFL-MPLUS2.txt`: https://raw.githubusercontent.com/google/fonts/main/ofl/mplus2/OFL.txt
- `OFL-MPLUS1Code.txt`: https://raw.githubusercontent.com/google/fonts/main/ofl/mplus1code/OFL.txt
- `OFL-YujiSyuku.txt`: https://raw.githubusercontent.com/google/fonts/main/ofl/yujisyuku/OFL.txt

## `YujiSyuku-ru.ttf` の切り出しコマンド

ロゴの「る」1 文字だけを切り出してサイズを抑えている（8.1MB → 2.4KB）。

```sh
curl -fsSL -o /tmp/YujiSyuku-Regular.ttf \
  https://raw.githubusercontent.com/google/fonts/main/ofl/yujisyuku/YujiSyuku-Regular.ttf
uvx --from fonttools pyftsubset /tmp/YujiSyuku-Regular.ttf \
  --text=る \
  --layout-features= \
  --no-hinting \
  --output-file=fonts/YujiSyuku-ru.ttf
```

## WOFF2 の変換コマンド

字形は削らず、形式だけ変える（AI の出力やファイルにどの漢字が出るか分からないため）。

```sh
for f in MPLUS2-wght MPLUS1Code-wght; do
  uvx --from 'fonttools[woff]' fonttools ttLib.woff2 compress \
    -o fonts/$f.woff2 fonts/$f.ttf
done
```
