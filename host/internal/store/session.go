package store

import (
	"context"
	"database/sql"
	"encoding/json/v2"
	"errors"
	"log/slog"

	"github.com/itiwoja/remoru/internal/protocol"
)

const sessionCols = "id, repo_id, branch, worktree_path, last_seq, harness_sessions, rewind_generation, created_at, last_activity_at"

func scanSession(row interface{ Scan(...any) error }) (Session, error) {
	var s Session
	var hs string
	if err := row.Scan(&s.ID, &s.RepoID, &s.Branch, &s.WorktreePath, &s.LastSeq, &hs, &s.RewindGeneration, &s.CreatedAt, &s.LastActivityAt); err != nil {
		return Session{}, err
	}
	s.HarnessSessions = map[protocol.HarnessKind]string{}
	if err := json.Unmarshal([]byte(hs), &s.HarnessSessions); err != nil {
		// 壊れていても会話 ID を忘れるだけにして、セッションは読めるようにする
		slog.Warn("harness_sessions を読めないので空として扱います", "session", s.ID, "error", err)
		s.HarnessSessions = map[protocol.HarnessKind]string{}
	}
	return s, nil
}

func insertSession(ctx context.Context, tx *sql.Tx, repoID, branch, sessionID, path string, nowMs int64) (Session, error) {
	if repoID == "" || branch == "" || sessionID == "" {
		return Session{}, ErrInvalid
	}
	var one int
	switch err := tx.QueryRowContext(ctx, `SELECT 1 FROM repos WHERE id = ?`, repoID).Scan(&one); {
	case errors.Is(err, sql.ErrNoRows):
		return Session{}, ErrNotFound
	case err != nil:
		return Session{}, err
	}
	var existing string
	switch err := tx.QueryRowContext(ctx, `SELECT id FROM sessions WHERE repo_id = ? AND branch = ?`, repoID, branch).Scan(&existing); {
	case err == nil:
		return Session{}, &WorktreeExistsError{RepoID: repoID, Branch: branch, ExistingSessionID: existing}
	case !errors.Is(err, sql.ErrNoRows):
		return Session{}, err
	}
	switch err := tx.QueryRowContext(ctx, `SELECT 1 FROM sessions WHERE id = ?`, sessionID).Scan(&one); {
	case err == nil:
		// 使用中の ID で作ると last_seq が 0 に戻り、履歴を上書きしてしまう
		return Session{}, ErrSessionExists
	case !errors.Is(err, sql.ErrNoRows):
		return Session{}, err
	}
	return scanSession(tx.QueryRowContext(ctx, `INSERT INTO sessions (id, repo_id, branch, worktree_path, created_at, last_activity_at)
		VALUES (?, ?, ?, ?, ?, ?) RETURNING `+sessionCols, sessionID, repoID, branch, path, nowMs, nowMs))
}

// CreateSession はワークツリーのセッションを作る。同じブランチがあれば *WorktreeExistsError、
// ID が使用中なら ErrSessionExists、リポジトリが無ければ ErrNotFound。
func (s *Store) CreateSession(ctx context.Context, repoID, branch, sessionID, path string, nowMs int64) (Session, error) {
	var sess Session
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		var err error
		sess, err = insertSession(ctx, tx, repoID, branch, sessionID, path, nowMs)
		return err
	})
	return sess, err
}

// GetSession はセッションを ID で読む。無ければ ErrNotFound。
func (s *Store) GetSession(ctx context.Context, id string) (Session, error) {
	sess, err := scanSession(s.r.QueryRowContext(ctx, `SELECT `+sessionCols+` FROM sessions WHERE id = ?`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return Session{}, ErrNotFound
	}
	return sess, err
}

// GetSessionByBranch はリポジトリとブランチでセッションを読む。無ければ ErrNotFound。
func (s *Store) GetSessionByBranch(ctx context.Context, repoID, branch string) (Session, error) {
	sess, err := scanSession(s.r.QueryRowContext(ctx, `SELECT `+sessionCols+` FROM sessions WHERE repo_id = ? AND branch = ?`, repoID, branch))
	if errors.Is(err, sql.ErrNoRows) {
		return Session{}, ErrNotFound
	}
	return sess, err
}

// ListSessions はリポジトリのセッションをブランチ名の順で返す。
func (s *Store) ListSessions(ctx context.Context, repoID string) ([]Session, error) {
	rows, err := s.r.QueryContext(ctx, `SELECT `+sessionCols+` FROM sessions WHERE repo_id = ? ORDER BY branch`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []Session
	for rows.Next() {
		sess, err := scanSession(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, sess)
	}
	return out, rows.Err()
}

// DeleteSession はセッションを消す。履歴は外部キーの連鎖で消える。あったら true。
func (s *Store) DeleteSession(ctx context.Context, id string) (bool, error) {
	var n int64
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		res, err := tx.ExecContext(ctx, `DELETE FROM sessions WHERE id = ?`, id)
		if err != nil {
			return err
		}
		n, err = res.RowsAffected()
		return err
	})
	return n > 0, err
}

// UpdateSessionBranch はセッションのブランチ名を更新する。同じリポジトリ・ブランチが既にあれば *WorktreeExistsError。
func (s *Store) UpdateSessionBranch(ctx context.Context, sessionID, branch string) (Session, error) {
	if sessionID == "" || branch == "" {
		return Session{}, ErrInvalid
	}
	var sess Session
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		cur, err := scanSession(tx.QueryRowContext(ctx, `SELECT `+sessionCols+` FROM sessions WHERE id = ?`, sessionID))
		if errors.Is(err, sql.ErrNoRows) {
			return ErrNotFound
		}
		if err != nil {
			return err
		}
		if cur.Branch == branch {
			sess = cur
			return nil
		}
		var existing string
		switch err := tx.QueryRowContext(ctx, `SELECT id FROM sessions WHERE repo_id = ? AND branch = ?`, cur.RepoID, branch).Scan(&existing); {
		case err == nil:
			return &WorktreeExistsError{RepoID: cur.RepoID, Branch: branch, ExistingSessionID: existing}
		case !errors.Is(err, sql.ErrNoRows):
			return err
		}
		sess, err = scanSession(tx.QueryRowContext(ctx, `UPDATE sessions SET branch = ? WHERE id = ? RETURNING `+sessionCols, branch, sessionID))
		return err
	})
	return sess, err
}

// SetHarnessSessionIfGeneration は rewind_generation が gen のときだけ会話 ID を保存する。
// 巻き戻しで世代が進んでいたら何もせず false（旧実行が会話 ID を書き戻すのを防ぐ）。
func (s *Store) SetHarnessSessionIfGeneration(ctx context.Context, sessionID string, h protocol.HarnessKind, harnessSessionID string, gen uint64) (bool, error) {
	var updated bool
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		sess, err := scanSession(tx.QueryRowContext(ctx, `SELECT `+sessionCols+` FROM sessions WHERE id = ?`, sessionID))
		if errors.Is(err, sql.ErrNoRows) {
			return ErrNotFound
		}
		if err != nil {
			return err
		}
		if sess.RewindGeneration != gen {
			return nil
		}
		sess.HarnessSessions[h] = harnessSessionID
		b, err := json.Marshal(sess.HarnessSessions, json.Deterministic(true))
		if err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, `UPDATE sessions SET harness_sessions = ? WHERE id = ?`, string(b), sessionID); err != nil {
			return err
		}
		updated = true
		return nil
	})
	return updated, err
}
