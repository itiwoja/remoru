# 04. 保存（SQLite）

ホストの `remoru.db` 1ファイル（WAL を使うので `remoru.db-wal`・`remoru.db-shm` が横にできる）に、リポジトリ・ワークツリー・セッション・履歴・ホスト設定を置く。

DB に置かないもの：

- ペアリングトークン：0600 のファイル（[03](03_architecture.md#ホスト)）
- AI のクレデンシャル：各ハーネスの保存先（remoru は持たない）
- UI 設定：クライアント側
- ワークツリーのファイル：ファイルシステムが正本
- チャットに添えた画像：データディレクトリの `attachments/<session_id>/` のファイル（履歴の本文にはそのパスだけを残す。[03](03_architecture.md#ホスト)）

## 決まり

- ドライバは `modernc.org/sqlite`（純 Go。cgo を使わず、静的な単一バイナリにする）
- 開くたびに `PRAGMA journal_mode=WAL`・`foreign_keys=ON`・`busy_timeout=5000`・`synchronous=NORMAL` を設定する
- 書き込みは 1 つの接続（`SetMaxOpenConns(1)`）に集めて順に行う。トランザクションは `BEGIN IMMEDIATE` で始める。読み取りは別の接続のプール（`query_only`）で行い、書き込みを待たない
- WAL なので、`serve` の稼働中でも別のプロセス（`dump` / `export` / `verify`）が読み取り専用で開いて一貫した内容を読める
- `repo_id` と `session_id` は ULID（TEXT）
- 時刻は UTC の epoch ミリ秒（INTEGER）
- 構造のある値（パートの中身・ジャーナルの data・`harness_sessions`・ホスト設定の値）は UTF-8 の JSON（TEXT）。読んだときに足りないフィールドは既定値で埋める。シェル出力だけは BLOB
- 削除は物理削除だけ。親の行を消したら子の行は `ON DELETE CASCADE` で消える
- ブランチ名は TEXT のまま持ち、`/` で分けない

## 表

### `repos`

| 列 | 型 | 中身 |
|---|---|---|
| `id` | TEXT PK | ULID |
| `name` | TEXT | 表示名 |
| `remote_url` | TEXT | |
| `path` | TEXT | メインワークツリーのパス |
| `default_harness` | TEXT | `pi` / `claude-code` / `antigravity`。既定は `pi` |
| `clone_state` | TEXT | `cloning` / `ready` / `failed` |
| `created_at` | INTEGER | |

### `sessions`

ワークツリーとセッションは 1 対 1 なので、1 つの表に持つ。

| 列 | 型 | 中身 |
|---|---|---|
| `id` | TEXT PK | ULID（`sessionId`） |
| `repo_id` | TEXT | `repos.id`（`ON DELETE CASCADE`） |
| `branch` | TEXT | |
| `worktree_path` | TEXT | |
| `last_seq` | INTEGER | このセッションで最後に振った `seq`。セッションを作ったときは 0 |
| `harness_sessions` | TEXT | ハーネスごとの会話 ID の JSON。`{ "pi": "…", "claude-code": "…", "antigravity": "…" }`。続きから再開するのに使う |
| `rewind_generation` | INTEGER | 巻き戻し回数。旧実行が後から `harness_sessions` を書き戻すのを防ぐ世代番号 |
| `created_at` | INTEGER | |
| `last_activity_at` | INTEGER | スレッド一覧の並び順 |

- `UNIQUE (repo_id, branch)`：同じブランチのワークツリーは 2 つ作れない

### `messages`

| 列 | 型 | 中身 |
|---|---|---|
| `session_id` | TEXT | `sessions.id`（`ON DELETE CASCADE`） |
| `seq` | INTEGER | セッション内の連番。`sessions.last_seq` の更新と同じトランザクションで振る |
| `role` | TEXT | `user` / `assistant` |
| `kind` | TEXT | `chat` / `shell` / `compact`（会話の要約。role は `assistant`、user の発言を伴わない） |
| `content` | TEXT | user の chat なら発言、shell ならコマンド（`!` は除く）。assistant の chat では空で、中身は `parts` に持つ。compact では要約の方針の指示（無ければ空） |
| `harness`・`model`・`effort` | TEXT | chat・compact のとき。effort はハーネスが対応しなければ NULL |
| `status` | TEXT | `running` / `complete` / `interrupted` / `failed`。実行を始めたら `running` で作り、終わったら書き換える |
| `exit_code`・`output_bytes`・`output_truncated` | INTEGER | shell のとき。`output_bytes` は古いチャンクを消した後も減らさない累計で、消したら `output_truncated` を 1 にする |
| `created_at` | INTEGER | |

- `PRIMARY KEY (session_id, seq)`
- スレッドの初期表示は `seq` の大きい方から最大 500 件読む。応答のサイズ上限に達したらその手前で区切る。遡るときは返した中で最小の seq より前を読む
- シェル出力の本体はメッセージに入れず、`shell_chunks` に保存する。クライアントは履歴の `seq` を指定して別に取得する
- ホストの起動時に `status = 'running'` の行を `interrupted` に直す（シェルも同じ）

### `parts`

AI の応答を、届いた順に追記で持つ。大きな JSON を書き直さずに済み、途中で落ちても届いた分は残る。

| 列 | 型 | 中身 |
|---|---|---|
| `session_id`・`seq` | | `messages` への外部キー（`ON DELETE CASCADE`）。親のメッセージが無ければ書かない |
| `part_no` | INTEGER | 応答の中の連番 |
| `kind` | TEXT | 下の表 |
| `data` | TEXT | 下の表のフィールドの JSON |

- `PRIMARY KEY (session_id, seq, part_no)`。`data` には `kind` 以外のフィールドを入れる

| `kind` | フィールド | 画面 |
|---|---|---|
| `text` | `text` | 本文。続けて届いた分は 500ms ごとに1パートへまとめて書く（区切りは文の途中にもなる。読む側は続けて並んだ `text` パートをつないで 1 つの本文として扱う） |
| `tool` | `toolId`・`name`・`summary`・`state`（`running` / `done` / `failed`。欠けていたら `done` として読む） | 作業の行。`state` が変わったら同じパートを書き換える |
| `file_edit` | `path`・`added`・`removed` | 編集したファイルのカード |
| `compaction` | `reason`（`manual` / `threshold` / `overflow`）・`summary`（要約の本文）・`tokensBefore`・`tokensAfter`（見積もり。取れなければ null） | 要約の区切りのカード。手動の要約（`kind: compact`）と、実行の途中のハーネスの自動の要約の両方 |

### `shell_chunks`

| 列 | 型 | 中身 |
|---|---|---|
| `session_id`・`seq` | | `messages` への外部キー（`ON DELETE CASCADE`） |
| `chunk_no` | INTEGER | |
| `data` | BLOB | シェル出力の生のバイト。1 チャンク 64KB |

- `PRIMARY KEY (session_id, seq, chunk_no)`
- 1 メッセージの合計が 10MB（160 チャンク）を超えたら古いチャンクから消す

### `journal`

再同期用のイベント（[05](05_api.md#再接続と再同期)）。

| 列 | 型 | 中身 |
|---|---|---|
| `seq` | INTEGER PRIMARY KEY AUTOINCREMENT | 通し番号。`AUTOINCREMENT` なので、掃除して空になっても番号は戻らない |
| `type` | TEXT | イベントの `type`（`chat.done` など） |
| `data` | TEXT | イベントの data の JSON |
| `created_at` | INTEGER | |

### `config`

| 列 | 型 | 中身 |
|---|---|---|
| `name` | TEXT PK | `repos_root`・`default_harness`・`install_done` |
| `value` | TEXT | JSON |

- 知らない `name` は読み飛ばす

## 削除

- リポジトリ：`repos` の行を消す。`sessions` 以下（`messages`・`parts`・`shell_chunks`）は連鎖で消える。ファイルの削除は git 側で行う
- ワークツリー：`sessions` の行を消す。以下は連鎖で消える
- 巻き戻し（発言の編集・再送信）：指定 `seq` 以降の `messages` を 1 トランザクションで物理削除し（`parts`・`shell_chunks` は連鎖で消える）、`sessions.harness_sessions` を空にする。`last_seq` は戻さず単調増加のまま（消した分は欠番にし、`hist.load` / `hist.more` は欠番を飛ばして返す）
- シェル出力：10MB を超えた古いチャンク
- ジャーナル：作られてから 7 日を過ぎたもの。古い `seq` から順に消し、7 日以内のものに当たったら止める（途中に欠番を作らない。時計が戻って時刻の順が逆になったものは、前が消えるまで残る）

## 版の移行

- スキーマの版は `PRAGMA user_version` に持つ
- 移行は版ごとの SQL をバイナリに埋め込み、ホストの起動時に DB の版から順にすべて当てる。1 つの版の移行は 1 トランザクションで行う
- DB の版がホストより新しければ、起動を止めて「新しい remoru で作られた DB です」と出す
- Rust 版のホストの `remoru.redb` からは移さない（正式版の前のため）。残っていても読まず、消しもしない
