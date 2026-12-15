# 05. 通信（WebSocket）

## 共通

- 接続先：exe（後の版）は `ws://<host>:4649/remoru`。Web はページと同じオリジンの `/remoru`（HTTPS なら `wss://`）。暗号化は Tailscale に任せる
- Origin 検査：`Origin` ヘッダがあれば、Origin のホスト名とポートが `Host` ヘッダと一致するときだけ受け付ける。スキームは比べない（`tailscale serve` 経由だと Origin は `https://`、ホストへは http で届くため。`Host` は ts.net の名前のまま届くことを確認済み）。ないとき（exe）は受け付ける。拒否は HTTP 403
- JSON（UTF-8）。1メッセージを1テキストフレームで送る。フィールド名は camelCase、`type` は `ドメイン.動詞`、日時は ISO 8601（UTC）
- keepalive：ホストが 30 秒ごとに ping を送る。2回続けて pong がなければ切断とみなす
- 生存の目印：ブラウザは WebSocket の ping を JavaScript に見せないので、ホストは `host.status` を 25 秒ごとに送る。Web はつながった後 60 秒（25 秒×2＋余裕）何も届かなければ切断とみなす
- 上限：ホストの受信は1メッセージ・1フレームとも 13 MiB。`file.save` は最大 2 MiB の本文を 1 フレームで送る。本文が JSON のエスケープで最大6倍になっても、付帯情報ごと収まる大きさにする。`conn.hello` を処理し終えていない接続は 16 本までで、超えたら HTTP 503。送信キューに 5 秒入らないとき、または `*.chunk` でキューが満杯のときはその接続を切る（続きは再同期で送る）
- 同時接続は1台（exe と Web を合わせて数える）。正しいトークンで新しい `conn.hello` が来たら、古い接続に `conn.deny`（`SUPERSEDED`）を送って切る

### エンベロープ

```json
{ "v": 1, "id": "c-000042", "type": "chat.send", "ref": null, "seq": null, "data": {}, "error": null }
```

| フィールド | 中身 |
|---|---|
| `v` | プロトコルの版。初版は 1 |
| `id` | 送る側が振る ID。`c-` / `h-` ＋連番 |
| `ref` | 応答なら、元のリクエストの `id`。イベントは null |
| `seq` | ジャーナルに残すイベントにだけ付く通し番号 |
| `error` | 失敗のとき `{ code, message, details }`。HTTP のステータスコードは使わない。message は固定文言 |

### エラーコード

| code | 意味 |
|---|---|
| `AUTH_FAILED` | トークンが違う（`conn.deny`） |
| `PROTOCOL_VERSION_MISMATCH` | `v` が違う（`conn.deny`） |
| `SUPERSEDED` | 別の端末が接続した（`conn.deny`）。自動で再接続しない |
| `INVALID_PARAM` | パラメータが不正。バイナリや 2MB を超えるファイルの読み込みも含む |
| `NOT_FOUND` | 対象がない |
| `CLONE_FAILED` | clone の失敗。`details` に `reason` |
| `HARNESS_UNAVAILABLE` | ハーネスが使えない（CLI が見つからない、認証・規約エラー、異常終了） |
| `FILE_CONFLICT` | 保存時に `baseRev` が合わない。`details` に `currentRev` と `currentContent` |
| `SESSION_EXISTS` | 同じブランチのワークツリーがある。`details.sessionId` |
| `SEQ_TOO_OLD` | 再同期の起点がジャーナルより古い |
| `INTERNAL` | ホストの内部エラー |

## メッセージ

C→H はクライアントからホスト、H→C はその逆。★ はジャーナルに残す（`seq` が付く）イベント。

### 接続

| type | 向き | data |
|---|---|---|
| `conn.hello` | C→H | `token`、`clientVersion`、`clientOs`（`windows` / `linux` / `web`）、`userAgent`（Web・任意）。接続して 10 秒以内に最初に送る。それより前のメッセージは捨てる |
| `conn.welcome` | H→C | `hostVersion`、`currentSeq`、`capabilities`（使えるハーネス。`harness` と同じ値の配列）、`activeRuns`（切断中も動いている実行。`runId`・`sessionId`・`kind`（`chat` / `shell`）の配列） |
| `conn.deny` | H→C | エラーだけ。送ったあと切る |
| `host.status` | H→C | `uptimeSec`（稼働時間・秒）、`activeRuns`（実行中の数）、`clients`（接続中のクライアントの台数）。接続直後・変化時・25 秒ごと |
| `conn.resync` | C→H | `lastSeq` |
| `conn.resync.event` | H→C | 抜けていたイベントを元の `seq` のまま送る |

### リポジトリ・ワークツリー

| type | 向き | data |
|---|---|---|
| `repo.list` | C→H | 応答：`repos[]`（`repoId`・`name`・`defaultBranch`・`harness`・`status`） |
| `repo.add` | C→H | `url`（リポジトリのハーネスは Pi で始まる）。応答：`repoId`、`status: cloning` |
| `repo.cloneProgress` | H→C | `repoId`、`phase`（`connecting` / `receiving` / `checkout` / `done`）、`receivedBytes`、`message`（なければ null） |
| `repo.changed` ★ | H→C | `repos[]`（`repo.list` の応答と同じ形。`status` は `cloning` / `ready` / `failed`） |
| `repo.setHarness` | C→H | `repoId`、`harness` |
| `repo.delete` | C→H | `repoId`。clone 中なら断る |
| `tree.list` | C→H | `repoId`。応答：`worktrees[]`（`branch`・`isMain`・`sessionId`）。`git worktree list` と照合し、実体のワークツリーが無くなったセッションの削除・外で作られたワークツリーのセッション登録・ブランチ名の同期をしてから返す |
| `tree.create` | C→H | `repoId`、`branch`、`baseBranch`。応答：`tree.list` の `worktrees[]` の1件（`branch`・`isMain: false`・`sessionId`）。同じブランチがあれば `SESSION_EXISTS`（`details.sessionId`） |
| `tree.delete` | C→H | `sessionId` |

### Issue

| type | 向き | data |
|---|---|---|
| `issue.list` | C→H | `repoIds[]`（空なら GitHub の登録済みリポジトリすべて）、`kind`（`issue` / `pull`。空なら `issue`）、`state`（`open` / `closed`）、`assignedToMe`（true ならホストの GitHub のアカウントに割り当てられたものだけ）、`page`（1 から。最大 34）。応答：`issues[]`（`repoId`・`kind`（`issue` / `pull`）・`number`・`title`・`state`（`open` / `closed`）・`author`（ログイン名。消えたアカウントは `ghost`）・`assignees[]`（ログイン名）・`labels[]`（`name`・`color`（6 桁の 16 進。`#` なし））・`comments`（コメント数）・`createdAt`・`updatedAt`・`url`（GitHub のページ））、`totalCount`（条件に合う件数）、`hasMore`（続きのページがあるか）。GitHub の検索 API（`is:issue`（`is:pull`）`state:… repo:… assignee:@me`）で更新の新しい順に 1 ページ 30 件を読む |
| `issue.get` | C→H | `repoId`、`number`。応答：`issue`（`issue.list` の 1 件に `body` を足したもの）、`comments[]`（`author`・`body`・`createdAt`。古い順に最大 100 件）、`commentsTruncated`（100 件を超えて省いたとき true）、`pull`（Issue なら null。プルリクエストなら `base`・`head`（取り込み先と元のブランチ。元が fork なら `owner:branch`）・`draft`・`merged`・`requestedReviewers[]`・`additions`・`deletions`・`changedFiles`・`files[]`（`path`・`status`（GitHub の `added` / `removed` / `modified` / `renamed` など）・`additions`・`deletions`・`patch`（unified diff の hunk。バイナリや大きすぎて GitHub が省いたときは空）。最大 100 件）・`filesTruncated`・`reviews[]`（`author`・`state`（`approved` / `changes_requested` / `commented` / `dismissed`）・`body`・`submittedAt`。古い順に最大 100 件。本文が空の `commented` と書きかけは省く）） |
| `issue.create` | C→H | `repoId`、`title`（前後の空白を外して空でなく 256 文字まで）、`body`（Markdown。65536 文字まで）。応答：`issue`（`issue.list` の 1 件の形） |
| `issue.comment` | C→H | `repoId`、`number`、`body`（空でなく 65536 文字まで）。応答：`comment`（`issue.get` の `comments[]` の 1 件の形） |
| `issue.assignable` | C→H | `repoId`。応答：`logins[]`（担当にできる人のログイン名。最大 100） |
| `issue.setAssignees` | C→H | `repoId`、`number`、`assignees[]`（新しい担当者の全員。空なら外す。10 人まで。ログイン名は英数字とハイフンで 39 文字まで）。応答：`assignees[]`（GitHub が受け付けたあとの担当者） |

- clone 済みでない・存在しない `repoId` は `NOT_FOUND`。remote URL が `github.com` でなければ `INVALID_PARAM`（`repoIds[]` が空で GitHub のリポジトリが 1 つも無いときも）。認証が無いのに `assignedToMe` なら `INVALID_PARAM`。GitHub が 404 を返したら `NOT_FOUND`（private を認証なしで読んだときも）、利用上限（403・429）とそのほかの失敗は `INTERNAL`。message は固定の文言（HTTP のステータスは足してよい）で、トークンを含めない
- 書き込み（`issue.create`・`issue.comment`・`issue.setAssignees`）は認証が無ければ GitHub を呼ばずに `INVALID_PARAM`。認証なしで呼び直さない。GitHub が 422（担当にできない人など）・401 を返したら `INVALID_PARAM`、404・403（権限が無いときも返る）は `NOT_FOUND`、利用上限とそのほかの失敗は `INTERNAL`
- その場で処理する（`repo.*` の専用キューに並べない）。GitHub への 1 回の要求の期限は 20 秒

### AI・チャット・シェル

| type | 向き | data |
|---|---|---|
| `ai.models` | C→H | `harness`（`pi` / `claude-code` / `antigravity`）。応答：`models[]`（`id`・`name`・`efforts[]`・`defaultEffort`）。ハーネスにログインしているアカウント（Pi は登録したプロバイダー）で使えるモデルだけを返す。`name` は画面に出す正式なモデル名（Claude Opus 5.5・Gemini 4 Neon など）で、`id` は実行で渡す値。`efforts[]` はハーネスの段階名そのまま（対応しなければ空） |
| `ai.providers` | C→H | `harness`。応答：`providers[]`（`id`・`name`・`custom`・`keyStatus`（`api_key` / `oauth` / `env` / `none`）・`baseUrl`・`api`（カスタムのときだけ。ほかは null）・`models[]`（カスタムのモデル ID。ほかは空）・`apiKey`（組み込みで API キーを登録できるなら true）・`loginLabel`（アカウントでログインできるときのハーネスの表記。できなければ null））、`customApis[]`（カスタムで選べる API の形式）。キーそのものは返さない |
| `ai.provider.save` | C→H | `harness`、`id`、`apiKey`（組み込みでは必須。カスタムで null なら登録済みのキーを残し、空文字なら消す）、`custom`（null なら組み込みのキーの登録。カスタムは `name`・`baseUrl`・`api`・`models[]`）。応答は `ai.providers` と同じ形。ID・URL・API の形式・モデルが不正、組み込みと同じ ID のカスタム、`!` で始まるキーは `INVALID_PARAM` |
| `ai.provider.delete` | C→H | `harness`、`id`。組み込みは登録したキー（ログインを含む）を、カスタムは項目ごと消す。Claude Code・Antigravity はログアウトする（`claude auth logout`・`agy logout`）。登録が無ければ `NOT_FOUND`。応答は `ai.providers` と同じ形 |
| `ai.login.start` | C→H | `harness`、`providerId`。アカウントでのログインを始める。応答：`loginId`。進み具合は `ai.login.step` で届く。ログインできないプロバイダーは `INVALID_PARAM`。進行中のログインがあれば取り消す（その `loginId` に `done`・`cancelled` が届く） |
| `ai.login.step` | H→C | `loginId`、`step`。`step` は `{ kind: "url", url, instructions }`（開くページ）/ `{ kind: "device_code", url, code }` / `{ kind: "prompt", promptId, input（`text` / `secret` / `select`）, message, placeholder, options[]（`id`・`label`・`description`。select のときだけ） }`（入力の求め）/ `{ kind: "prompt_closed", promptId }`（ほかの方法で済んで入力が要らなくなった）/ `{ kind: "info", message, links[]（`url`・`label`） }` / `{ kind: "progress", message }` / `{ kind: "done", status（`completed` / `cancelled` / `failed`）, error }`（最後に 1 回）。ジャーナルに入れない（再同期で送り直さない）。`url` は `http:`・`https:` だけを通し、Web はリンクとして開くだけにする。文はハーネスの文言をそのまま（英語のことがある）文字列として描く |
| `ai.login.answer` | C→H | `loginId`、`promptId`、`value`（select は選んだ `id`）。応答は空。そのログイン・入力の求めが無ければ `NOT_FOUND` |
| `ai.login.cancel` | C→H | `loginId`。応答は空。終わっていたら何もしない |
| `ai.usage` | C→H | `harness`（任意・null 可。省略なら利用可能なすべてのハーネス）、`force`（任意・true ならホスト側キャッシュを使わず取り直す）。応答：`providers[]`（登録済みプロバイダーごとに `harness`・`providerId`・`name`・`keyStatus`・`status`（`ok` / `unsupported` / `error`）・`plan`（null 可）・`windows[]`（`id`・`label`・`group`・`usedPercent`・`remainingPercent`・`resetsAt`・`limit`・`remaining`・`limitReached`）・`balance`（`currency`・`remaining`・`limit`・`used`・`usedDaily`・`usedWeekly`・`usedMonthly`・`resetPeriod`。無ければ null）・`fetchedAt`（RFC3339 UTC）・`error`（安全な文言。正常時は null）） |
| `ai.commands` | C→H | `sessionId`、`harness`（任意。省略ならリポジトリのハーネス）。応答：`commands[]`（`name`（`/` なし。スキルは `skill:` 付き）・`description`・`source`（`extension` / `prompt` / `skill` など））。そのワークツリーで `/name` と打ってハーネスへ prompt として送れるものだけ（ハーネス組み込みの対話専用コマンドは含まない） |
| `chat.send` | C→H | `sessionId`、`harness`、`model`、`effort`、`text`（`images` があれば空でよい）、`images`（任意・省略可。`mimeType`（`image/png` / `image/jpeg` / `image/gif` / `image/webp`）と `data`（base64）の配列、4 件まで。ホストは `attachments/<session_id>/` に保存し、`text` の後ろに `[Attached image: <絶対パス>]` の行を足したものを user の本文として履歴に残し、ハーネスへ渡す。形式・件数・base64 が不正なら `INVALID_PARAM`）、`rewindFromSeq`（任意・null 可。指定するとその `seq` 以降の履歴を消して送り直す）。応答：`runId`、`harnessContextFresh`（このハーネスがこのスレッドで初めて使われるか、巻き戻しにより会話 ID を作り直したためそれまでの会話を知らないとき true） |
| `chat.new` | C→H | `sessionId`。現在のスレッドの履歴をすべて消し、ハーネス会話 ID を初期化する。応答は空。実行中の AI・シェルは巻き戻しと同じ手順で中断してから消す |
| `chat.resume` | C→H | `sessionId`、`harness`。そのワークツリーで最新のハーネス会話を探して ID を保存し、次の `chat.send` から再開する。応答は空。再開できる会話が無ければ `NOT_FOUND`。表示済み履歴は復元しない |
| `chat.compact` | C→H | `sessionId`、`harness`、`model`、`effort`、`instructions`（要約の方針の指示。null 可）。会話を要約する（[01](01_requirements.md#会話の要約compact)）。応答：`runId`。以後は `chat.send` と同じく `chat.chunk`（`compaction` パート）と `chat.done` が届き、`chat.abort` で止められる。そのスレッドにハーネスの会話が無いとき、AI が実行中のときは `INVALID_PARAM`。応答の前に `kind: compact`・`status: running` の assistant を履歴へ追記する |
| `chat.chunk` | H→C | `sessionId`、`runId`、`chunkIndex`、`part`。`part` は `{ kind: "text", text }`（本文の追加分）/ `{ kind: "tool", toolId, name, summary, state }`（作業の行。同じ `toolId` は上書き）/ `{ kind: "file_edit", path, added, removed }` / `{ kind: "compaction", reason, summary, tokensBefore, tokensAfter }`（要約。追記）。形は [04 のパート](04_data.md) と同じ |
| `chat.done` ★ | H→C | `sessionId`、`runId`、`status`（`completed` / `aborted` / `failed`）、`error`、`usage`（`input`・`output` のトークン数。取れなければ null）、`truncated`（[再同期](#再接続と再同期)のために貯めた `chat.chunk` を上限で省いたとき true） |
| `chat.abort` | C→H | `runId` |
| `shell.exec` | C→H | `sessionId`、`command`。応答：`runId` |
| `shell.chunk` | H→C | `sessionId`、`runId`、`chunkIndex`、`data` |
| `shell.exit` ★ | H→C | `sessionId`、`runId`、`status`（`exited` / `aborted`）、`exitCode`、`truncated` |
| `shell.abort` | C→H | `runId` |
| `shell.output` | C→H | `sessionId`、履歴の `seq`、`offset`（最初は 0）。応答：`data`（出力のテキスト）、`nextOffset`（続きがなければ null） |

- `chat.abort` / `shell.abort` は、終わっている・知らない `runId` でも成功を返す
- `shell.output` は指定セッションの終了済みシェル履歴だけを対象にする。`offset` は保持された出力の先頭からのバイト位置で、1 回に最大 256 KiB の元データを読む。UTF-8 がページ境界にまたがる場合は次のページへ回し、不正なバイト列は置換文字にする。対象がなければ `NOT_FOUND`、実行中なら `INVALID_PARAM` を返す
- `chat.chunk` の `text` は本文の追加分（ストアへは 500ms ごとにまとめて書く）。ハーネスの本文のブロック（応答・content block・step）が変わったところでは、追加分の先頭に空行を足し、前の段落とくっつけない。`tool` は同じ `toolId` を上書き、`file_edit` は追記。`chat.chunk` はジャーナルに残さない
- `chat.done` は ★ なので `conn.resync` で元の `type`・`seq`・`data` のまま再送される。クライアントはそのページで開始した `runId` だけを通知対象にし、再送分は通知しない。表示は `hist.load` を正とする
- `chat.done.truncated` が true なら、再同期用のチャンク貯めが欠けているので `hist.load` で取り直す。本体はストアに永続化済み
- `chat.send` は応答を返す前に user と `status: running` の assistant を履歴へ追記する。クライアントはライブカードと履歴が重複しないよう抑える
- `chat.send` に `rewindFromSeq` を指定すると、巻き戻しと再送を 1 要求で行う。まず対象セッションにセッション単位の排他ゲートを取り（すでに開始処理中の `shell.exec` 等は `active_runs` 登録完了を待ってから中断対象に含め、巻き戻し中に届いた同セッションの新規実行開始は `INTERNAL` で拒否する）、そのセッションで動いている AI・シェルを中断して終わりを待つ。期限内に終了を確認できなかった場合は `INTERNAL` を返し、履歴の削除も `harness_sessions` の変更も行わない。終了を確認できたら、指定 `seq` 以降の `messages`・`parts`・`shell_chunks` の行を物理削除して `harness_sessions` をすべてクリア（世代番号を進め、旧実行が後から会話 ID を書き戻せないようにする）したうえで、新しい user / assistant メッセージを追記して実行を始める。`last_seq` は戻さず欠番とする。存在しない `seq`（別セッションにしかない `seq` を含む）は `NOT_FOUND`、0 や自分の発言（`role: user` かつ `kind: chat`）以外の `seq` は `INVALID_PARAM` を返し、実行の中断も履歴の削除も行わない
- 巻き戻しで消した過去の実行の `chat.done` / `shell.exit` はジャーナル（★）に残る。再同期で届いてもクライアントは `hist.load` を正として無視する
- 1 スレッドで同時に走らせる AI 実行はクライアントが 1 つに制限する。ホストは `chat.send`（巻き戻しを含む）の受け付けを `repo.*` / `tree.*` と同じ専用キューで直列化するが、実行タスクの並列実行は止めない
- AI 完了通知は、クライアントが `chat.done` を受けて自分で出す

### ファイル・履歴

| type | 向き | data |
|---|---|---|
| `file.list` | C→H | `sessionId`、`path`。1階層ずつ返す（`entries[]`：`name`・`kind`） |
| `file.read` | C→H | `sessionId`、`path`。応答：`path`、`rev`、`content`。`rev` は内容の SHA-256（16進）。2MB を超えるファイルは `INVALID_PARAM` |
| `file.save` | C→H | `sessionId`、`path`、`baseRev`、`content` |
| `file.changed` ★ | H→C | `sessionId`、`changes[]`（`path`・`rev`）。AI・シェルの実行が終わったときに、変わったパスをまとめて1回送る |
| `hist.load` | C→H | `sessionId`。応答：直近 500 件の `messages[]`（各項目は [04 のメッセージ](04_data.md) と同じ形：`seq`・`role`・`kind`・`content`・`harness`・`model`・`effort`・`status`・`exitCode`・`outputBytes`・`outputTruncated`・`createdAt`。assistant の chat と compact だけ `parts[]`（[04 のパート](04_data.md)）が付き、それ以外は null）、`oldestSeq`（メッセージが無ければ null）、`hasMore` |
| `hist.more` | C→H | `sessionId`、`beforeSeq`、`limit`。応答は `hist.load` と同じ形。`beforeSeq` は `messages.seq`（セッション内連番） |

- `hist.load` / `hist.more` は直近から最大 500 件を、応答の `data` を JSON 化したサイズが 8 MiB 以下になるように区切って返す。サイズで区切ったときも `oldestSeq` は返した中で最も古い `seq` を指し、続きがあれば `hasMore` は true になる。1 件だけでも上限に収まらない場合は、省略したことがわかる表示用プレビューを同じ `seq` で返す。ストアの元データは変更しない
- `hist.more` は `SEQ_TOO_OLD` を返さない。メッセージは期限削除しないため、末端は空の `messages[]` と `hasMore: false` になる。`SEQ_TOO_OLD` は `conn.resync` のグローバル `lastSeq` が保持期間を外れたときのエラー
- **M2 の未解決事項**: `HistMessage` に実行を識別する `runId`、`ShellExecResponse` に `seq` が無いため、同一セッションでまったく同じコマンドが複数並列に実行されたとき、Web はライブのシェルカードと履歴のメッセージを一意に対応付けられない。M2 ではコマンド文字列と終了コードで対応を推定して**重複表示を避ける**ことを優先する。別実行の完了履歴が遅れて届いた場合にライブカードを置き換えてしまう可能性が残る。厳密な対応が必要になった段階で protocol に識別子を追加する |

## 再接続と再同期

- ★ のイベントは通し番号 `seq` を付けて DB の `journal` に残す。残すのは 7 日分。ホストの起動時・定期処理・再同期時に期限を過ぎた分を削除する
- 再接続したら `conn.resync` で `lastSeq` を送る。ホストは抜けていたイベントを元の `seq` のまま送り、最後に完了の応答を返す
- `chat.chunk` / `shell.chunk` はジャーナルに残さない。実行ごとにメモリに貯め（上限 10MB、全実行の合計で 64MB。合計を超えたら最も古い実行の先頭から捨て、その実行の `truncated` を true にする）、再同期の完了後に貯めていた分をまとめて送る。`chunkIndex` は実行内で 0 から増える番号で、ライブ送信と再送で同じ値になる。クライアントは同じ `runId` の受信済み番号以下を捨てる。旧ホストから `chunkIndex` のないチャンクを受け取った場合は、従来どおり番号の検査をせずに処理する
- 貯めが 10MB を超えたら古い分から捨てて末尾 10MB を残し、`chat.done` / `shell.exit` の `truncated` を true にする。完了後、チャットは `hist.load`、シェル出力は `shell.output` で取り直せる
- `SEQ_TOO_OLD` なら、`repo.list`・`tree.list`・`hist.load`・開いているファイルの `file.read` で取り直す
- `file.save` は `baseRev` で衝突を見るので、送り直しても二重に書かない。新規作成（`baseRev` 空）は上書きしないハードリンク（`linkat`）で外部作成との競合を原子的に検知する。既存ファイルの上書きは一時ファイルへの書き出し後に置換直前で `baseRev` を再照合して競合窓を最小化するが、POSIX `renameat` の仕様上、最終再照合から置換までの極小区間（マイクロ秒単位）で外部プロセスが同時更新した場合の衝突検知までは完全には保証できない

## HTTP（Web の配信）

- `GET /` は `index.html`（`Cache-Control: no-cache`）、`GET /assets/*` はハッシュ付きのファイル（`public, max-age=31536000, immutable`）。ほかのパスは 404
- 認証はしない。操作はすべて WebSocket の `conn.hello` のあと
- ヘッダ：`Content-Security-Policy: default-src 'self'; connect-src 'self'; img-src 'self' data:`、`X-Content-Type-Options: nosniff`、`Referrer-Policy: no-referrer`
- gzip / br で圧縮して返す
- 実機確認（2026-12-02、tailscale 1.104.7）：`tailscale serve --bg <port>` で `https://<マシン名>.<tailnet>.ts.net` を `http://127.0.0.1:<port>` にプロキシした経路で `wss://…/remoru` の WebSocket がつながり、`conn.hello` → `conn.welcome` まで届くことを確認。WebSocket のアップグレードは tailscale 側で特別な設定なしに透過的に通る
