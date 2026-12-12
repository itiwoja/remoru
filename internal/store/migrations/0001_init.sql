-- docs/design/04_data.md「表」の最初の版。
CREATE TABLE repos (
  id              TEXT PRIMARY KEY,
  name            TEXT NOT NULL,
  remote_url      TEXT NOT NULL,
  path            TEXT NOT NULL,
  default_harness TEXT NOT NULL DEFAULT 'pi',
  clone_state     TEXT NOT NULL,
  created_at      INTEGER NOT NULL
) STRICT;

-- ワークツリーとセッションは 1 対 1 なので 1 つの表に持つ。
CREATE TABLE sessions (
  id                TEXT PRIMARY KEY,
  repo_id           TEXT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
  branch            TEXT NOT NULL,
  worktree_path     TEXT NOT NULL,
  last_seq          INTEGER NOT NULL DEFAULT 0,
  harness_sessions  TEXT NOT NULL DEFAULT '{}',
  rewind_generation INTEGER NOT NULL DEFAULT 0,
  created_at        INTEGER NOT NULL,
  last_activity_at  INTEGER NOT NULL,
  UNIQUE (repo_id, branch)
) STRICT;

CREATE TABLE messages (
  session_id       TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
  seq              INTEGER NOT NULL,
  role             TEXT NOT NULL,
  kind             TEXT NOT NULL,
  content          TEXT NOT NULL DEFAULT '',
  harness          TEXT,
  model            TEXT,
  effort           TEXT,
  status           TEXT NOT NULL,
  exit_code        INTEGER,
  output_bytes     INTEGER,
  output_truncated INTEGER,
  created_at       INTEGER NOT NULL,
  PRIMARY KEY (session_id, seq)
) STRICT, WITHOUT ROWID;

CREATE TABLE parts (
  session_id TEXT NOT NULL,
  seq        INTEGER NOT NULL,
  part_no    INTEGER NOT NULL,
  kind       TEXT NOT NULL,
  data       TEXT NOT NULL,
  PRIMARY KEY (session_id, seq, part_no),
  FOREIGN KEY (session_id, seq) REFERENCES messages(session_id, seq) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE shell_chunks (
  session_id TEXT NOT NULL,
  seq        INTEGER NOT NULL,
  chunk_no   INTEGER NOT NULL,
  data       BLOB NOT NULL,
  PRIMARY KEY (session_id, seq, chunk_no),
  FOREIGN KEY (session_id, seq) REFERENCES messages(session_id, seq) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

-- AUTOINCREMENT なので、掃除して空になっても seq は戻らない。
CREATE TABLE journal (
  seq        INTEGER PRIMARY KEY AUTOINCREMENT,
  type       TEXT NOT NULL,
  data       TEXT NOT NULL,
  created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE config (
  name  TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;
