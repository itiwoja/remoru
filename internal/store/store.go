// Package store はホストの保存層（SQLite）。
//
// 仕様は docs/design/04_data.md・03_architecture.md「動き方」・05_api.md「再接続と再同期」。
//   - 書き込みは 1 つの接続（SetMaxOpenConns(1)）に集めて順に行う
//   - 読み取りは別の接続のプールで行い、WAL なので書き込みを待たない
package store

import (
	"context"
	"database/sql"
	"embed"
	"errors"
	"fmt"
	"io/fs"
	"net/url"
	"os"
	"sort"

	_ "modernc.org/sqlite" // database/sql のドライバ "sqlite"
)

//go:embed migrations/*.sql
var migrationFS embed.FS

// Store は SQLite の DB を開いたもの。複数の goroutine から同時に使ってよい。
type Store struct {
	w *sql.DB // 書き込み用。接続は 1 つだけ
	r *sql.DB // 読み取り用
}

var (
	// ErrNotFound は対象の行が無い。
	ErrNotFound = errors.New("store: not found")
	// ErrSessionExists はセッション ID がすでに使われている。
	ErrSessionExists = errors.New("store: session id already in use")
	// ErrNewerSchema は DB の版がこのホストより新しい。
	ErrNewerSchema = errors.New("store: 新しい remoru で作られた DB です")
	// ErrInvalid は引数が正しくない。
	ErrInvalid = errors.New("store: invalid argument")
)

// WorktreeExistsError は同じリポジトリ・ブランチのワークツリーがすでにある。
type WorktreeExistsError struct {
	RepoID, Branch    string
	ExistingSessionID string
}

func (e *WorktreeExistsError) Error() string {
	return fmt.Sprintf("store: worktree %s/%s already exists (session %s)", e.RepoID, e.Branch, e.ExistingSessionID)
}

func dsn(path string, readOnly bool) string {
	q := url.Values{}
	for _, p := range []string{"journal_mode(WAL)", "foreign_keys(1)", "busy_timeout(5000)", "synchronous(NORMAL)"} {
		q.Add("_pragma", p)
	}
	if readOnly {
		q.Add("_pragma", "query_only(1)")
	} else {
		q.Set("_txlock", "immediate")
	}
	return "file:" + (&url.URL{Path: path}).EscapedPath() + "?" + q.Encode()
}

// Open は DB を開く。無ければ 0600 で作り、スキーマを最新の版まで移し、
// `running` のまま残っているメッセージを `interrupted` に直す。
func Open(ctx context.Context, path string) (*Store, error) {
	if err := createPrivateFile(path); err != nil {
		return nil, err
	}
	w, err := sql.Open("sqlite", dsn(path, false))
	if err != nil {
		return nil, err
	}
	w.SetMaxOpenConns(1)
	w.SetConnMaxLifetime(0)
	w.SetConnMaxIdleTime(0)
	s := &Store{w: w}
	if err := s.migrate(ctx); err != nil {
		w.Close()
		return nil, err
	}
	if _, err := s.RecoverRunningMessages(ctx); err != nil {
		w.Close()
		return nil, err
	}
	r, err := sql.Open("sqlite", dsn(path, true))
	if err != nil {
		w.Close()
		return nil, err
	}
	s.r = r
	return s, nil
}

// Close は DB を閉じる。
func (s *Store) Close() error {
	if s.w == nil {
		return s.r.Close()
	}
	return errors.Join(s.r.Close(), s.w.Close())
}

// createPrivateFile は DB ファイルが無ければ 0600 の空ファイルとして作る。
// SQLite は -wal・-shm を DB ファイルと同じ権限で作る。既にあるファイルの権限は変えない。
func createPrivateFile(path string) error {
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if errors.Is(err, fs.ErrExist) {
		return nil
	}
	if err != nil {
		return err
	}
	return f.Close()
}

func migrations() ([]string, error) {
	names, err := fs.Glob(migrationFS, "migrations/*.sql")
	if err != nil {
		return nil, err
	}
	sort.Strings(names)
	out := make([]string, 0, len(names))
	for _, n := range names {
		b, err := migrationFS.ReadFile(n)
		if err != nil {
			return nil, err
		}
		out = append(out, string(b))
	}
	return out, nil
}

// migrate は `PRAGMA user_version` から順に、版ごとの SQL を 1 トランザクションずつ当てる。
func (s *Store) migrate(ctx context.Context) error {
	all, err := migrations()
	if err != nil {
		return err
	}
	return s.migrateWith(ctx, all)
}

func (s *Store) migrateWith(ctx context.Context, all []string) error {
	v, err := s.SchemaVersion(ctx)
	if err != nil {
		return err
	}
	if v > len(all) {
		return fmt.Errorf("%w（DB の版 %d・このホストの版 %d）", ErrNewerSchema, v, len(all))
	}
	for i := v; i < len(all); i++ {
		err := s.writeTx(ctx, func(tx *sql.Tx) error {
			if _, err := tx.ExecContext(ctx, all[i]); err != nil {
				return fmt.Errorf("store: migration %d: %w", i+1, err)
			}
			_, err := tx.ExecContext(ctx, fmt.Sprintf("PRAGMA user_version = %d", i+1))
			return err
		})
		if err != nil {
			return err
		}
	}
	return nil
}

// SchemaVersion は DB のスキーマの版（`PRAGMA user_version`）を返す。
func (s *Store) SchemaVersion(ctx context.Context) (int, error) {
	db := s.w
	if db == nil {
		db = s.r
	}
	var v int
	err := db.QueryRowContext(ctx, "PRAGMA user_version").Scan(&v)
	return v, err
}

// writeTx は書き込み用の接続でトランザクションを開き、fn がエラーを返したら巻き戻す。
func (s *Store) writeTx(ctx context.Context, fn func(*sql.Tx) error) error {
	if s.w == nil {
		return ErrReadOnly
	}
	tx, err := s.w.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	if err := fn(tx); err != nil {
		return errors.Join(err, tx.Rollback())
	}
	return tx.Commit()
}

// readTx は読み取り用の接続で 1 つの読み取りトランザクションを開く（中の読み取りは一貫する）。
func (s *Store) readTx(ctx context.Context, fn func(*sql.Tx) error) error {
	tx, err := s.r.BeginTx(ctx, &sql.TxOptions{ReadOnly: true})
	if err != nil {
		return err
	}
	defer tx.Rollback()
	return fn(tx)
}
