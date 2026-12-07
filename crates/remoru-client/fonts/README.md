# 埋め込みフォント（remoru-client）

`docs/design/03_architecture.md`「技術」の方針に従い、すべて SIL Open Font License 1.1（OFL）のフォントを `ui/theme.slint` から `import` して exe に埋め込む。
Web（`web/src/style.css` の `@font-face`）も同じファイルを参照し、Vite が `web/dist/assets/` に書き出す（ホストの CSP が外部のフォントを止めるため）。

## 一覧

| ファイル | フォント名 | 入手元 URL | 取得日 | SHA256 | ライセンス |
|---|---|---|---|---|---|
| `MPLUS2-wght.ttf` | M PLUS 2（可変ウェイト） | https://raw.githubusercontent.com/google/fonts/main/ofl/mplus2/MPLUS2%5Bwght%5D.ttf | 2026-12-04 | `2e4f45c2391355fb03195da4854ffbe85fea49bfdff5cc51020238083af6b75c` | [OFL-MPLUS2.txt](./OFL-MPLUS2.txt) |
| `MPLUS1Code-wght.ttf` | M PLUS 1 Code（可変ウェイト） | https://raw.githubusercontent.com/google/fonts/main/ofl/mplus1code/MPLUS1Code%5Bwght%5D.ttf | 2026-12-04 | `ff68678c5bd7e9d9d6ab6d57e4355aabe30f6b8f8bff9bd59baf6a7807dcfd36` | [OFL-MPLUS1Code.txt](./OFL-MPLUS1Code.txt) |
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
  --output-file=crates/remoru-client/fonts/YujiSyuku-ru.ttf
```
