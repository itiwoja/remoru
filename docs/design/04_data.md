# 04. 保存（redb）

ホストの `remoru.redb` 1ファイルに、リポジトリ・ワークツリー・セッション・履歴・ホスト設定を置く。

DB に置かないもの：

- ペアリングトークン：0600 のファイル（[03](03_architecture.md#ホスト)）
- 導入の記録 `install.json`（0600、データディレクトリ直下）：`install` が成功したときの `repos_root` だけを持つ。稼働中は DB を読めないので、`install` の再実行が値の変更かどうかを見分けるのに使う（[03](03_architecture.md#導入)）
- AI のクレデンシャル：各 CLI の保存先（remoru は持たない）
- UI 設定：クライアント側
- ワークツリーのファイル：ファイルシステムが正本

## 決まり

- キーは `/` 区切り。ブランチ名はキーの最後の要素としてそのまま入れ、`/` で分けて読まない
- 連番・チャンク番号はビッグエンディアンの固定長で持つ（バイト順で並べると数値順になる）
- `repo_id` と `session_id` は ULID
- 時刻は UTC の epoch ミリ秒
- 値は UTF-8 の JSON（シェル出力だけは生のバイト）。読んだときに足りないフィールドは既定値で埋める
- 削除は物理削除だけ
- 一覧はプレフィックスのレンジスキャンで取る。インデックス用のキーは作らない

## キー

| キー | 値 |
|---|---|
| `meta/schema_version` | スキーマの版（u32） |
| `meta/journal_seq` | ジャーナルに最後に振った `seq`（u64）。ジャーナルを掃除して空になっても番号を戻さないために持つ。`journal/{seq}` の追加と同じトランザクションで更新する |
| `repo/{repo_id}` | `name`・`remote_url`・`path`（メインワークツリー）・`default_harness`（`pi` / `opencode` / `claude-code`。既定は `pi`）・`clone_state`（`cloning` / `ready` / `failed`）・`created_at` |
| `wt/{repo_id}/{branch}` | `path`・`session_id`・`created_at`。キーが一意なので、同じブランチのワークツリーは2つ作れない |
| `sess/{repo_id}/{session_id}` | `branch`・`worktree_path`・`last_seq`・`created_at`・`last_activity_at`（スレッド一覧の並び順）・`harness_sessions`（ハーネスごとの会話 ID。`{ "pi": "…", "claude-code": "…" }`。続きから再開するのに使う）・`rewind_generation`（巻き戻し回数。旧実行が後から `harness_sessions` を書き戻すのを防ぐ世代番号） |
| `msg/{session_id}/{seq}` | 下の表 |
| `part/{session_id}/{seq}/{part_no}` | AI の応答の中身。下の「パート」 |
| `shout/{session_id}/{seq}/{chunk_no}` | シェル出力。1チャンク 64KB |
| `journal/{seq}` | 再同期用のイベント（[05](05_api.md#再接続と再同期)）と `created_at`。7日分を残す |
| `cfg/{name}` | ホスト設定。`repos_root`・`default_harness`・`install_done`。知らないキーは読み飛ばす |

### メッセージ `msg/{session_id}/{seq}`

| フィールド | 中身 |
|---|---|
| `seq` | セッション内の連番。`last_seq` の更新と同じトランザクションで振る |
| `role` | `user` / `assistant` |
| `kind` | `chat` / `shell` |
| `content` | user の chat なら発言、shell ならコマンド（`!` は除く）。assistant の chat では空で、中身は `part` に持つ |
| `harness`・`model`・`effort` | chat のとき。effort はハーネスが対応しなければ null |
| `status` | `running` / `complete` / `interrupted` / `failed`。実行を始めたら `running` で作り、終わったら書き換える |
| `exit_code`・`output_bytes`・`output_truncated` | shell のとき。`output_bytes` は古いチャンクを消した後も減らさない累計で、消したら `output_truncated` を true にする |
| `created_at` | 作った時刻 |

- スレッドの初期表示は `msg/{session_id}/` を後ろから最大 500 件読む。応答のサイズ上限に達したらその手前で区切る。遡るときは返した中で最小の seq より前を読む
- シェル出力の本体はメッセージに入れず、`shout/{session_id}/{seq}/` に保存する。クライアントは履歴の `seq` を指定して別に取得する。合計が 10MB（160 チャンク）を超えたら古いチャンクから消す
- ホストの起動時に `status: running` のメッセージを探し、`interrupted` に直す（シェルも同じ）

### パート `part/{session_id}/{seq}/{part_no}`

AI の応答を、届いた順に追記で持つ。大きな JSON を書き直さずに済み、途中で落ちても届いた分は残る。

| `kind` | フィールド | 画面 |
|---|---|---|
| `text` | `text` | 本文。続けて届いた分は 500ms ごとに1パートへまとめて書く |
| `tool` | `toolId`・`name`・`summary`・`state`（`running` / `done` / `failed`。欠けていたら `done` として読む） | 作業の行。`state` が変わったら同じパートを書き換える |
| `file_edit` | `path`・`added`・`removed` | 編集したファイルのカード |

## 削除

- リポジトリ：`repo/{id}`、`wt/{repo_id}/*`、`sess/{repo_id}/*` と、そのセッションの `msg/*`・`part/*`・`shout/*` を消す。ファイルの削除は git 側で行う
- ワークツリー：その `wt`・`sess` と、そのセッションの `msg/*`・`part/*`・`shout/*` を消す
- 巻き戻し（発言の編集・再送信）：指定 `seq` 以降の `msg/{session_id}/{seq}`・`part/{session_id}/{seq}/*`・`shout/{session_id}/{seq}/*` を 1 トランザクションで物理削除し、`sess/{repo_id}/{session_id}` の `harness_sessions` を空にする。`last_seq` は戻さず単調増加のまま（消した分は欠番にし、`hist.load` / `hist.more` は欠番を飛ばして返す）
- シェル出力：10MB を超えた古いチャンク
- ジャーナル：作られてから 7 日を過ぎたもの。古い `seq` から順に消し、7 日以内のものに当たったら止める（途中に欠番を作らない。時計が戻って時刻の順が逆になったものは、前が消えるまで残る）

## 版の移行

- ホストの起動時に `meta/schema_version` を比べ、1つ前の版からだけ順に移す。2つ以上離れていたら `dump` して入れ直す
- フィールドを足すだけの変更では版を上げない
- DB の版がホストより新しければ、起動を止めて「新しい remoru で作られた DB です」と出す
