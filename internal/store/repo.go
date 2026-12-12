package store

import (
	"context"
	"database/sql"
	"errors"

	"github.com/itiwoja/remoru/internal/protocol"
)

const repoCols = "id, name, remote_url, path, default_harness, clone_state, created_at"

func scanRepo(row interface{ Scan(...any) error }) (Repo, error) {
	var r Repo
	err := row.Scan(&r.ID, &r.Name, &r.RemoteURL, &r.Path, &r.DefaultHarness, &r.CloneState, &r.CreatedAt)
	return r, err
}

// PutRepo はリポジトリを保存する（あれば上書き）。
func (s *Store) PutRepo(ctx context.Context, r Repo) error {
	if r.ID == "" {
		return ErrInvalid
	}
	if r.DefaultHarness == "" {
		r.DefaultHarness = protocol.HarnessKindPi
	}
	return s.writeTx(ctx, func(tx *sql.Tx) error {
		_, err := tx.ExecContext(ctx, `INSERT INTO repos (`+repoCols+`) VALUES (?, ?, ?, ?, ?, ?, ?)
			ON CONFLICT (id) DO UPDATE SET name = excluded.name, remote_url = excluded.remote_url, path = excluded.path,
			default_harness = excluded.default_harness, clone_state = excluded.clone_state, created_at = excluded.created_at`,
			r.ID, r.Name, r.RemoteURL, r.Path, r.DefaultHarness, r.CloneState, r.CreatedAt)
		return err
	})
}

// GetRepo はリポジトリを 1 件読む。無ければ ErrNotFound。
func (s *Store) GetRepo(ctx context.Context, id string) (Repo, error) {
	r, err := scanRepo(s.r.QueryRowContext(ctx, `SELECT `+repoCols+` FROM repos WHERE id = ?`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return Repo{}, ErrNotFound
	}
	return r, err
}

// ListRepos はリポジトリを id（ULID なので作った順）の昇順で返す。
func (s *Store) ListRepos(ctx context.Context) ([]Repo, error) {
	rows, err := s.r.QueryContext(ctx, `SELECT `+repoCols+` FROM repos ORDER BY id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []Repo
	for rows.Next() {
		r, err := scanRepo(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

func (s *Store) updateRepo(ctx context.Context, id, set string, arg any) (Repo, error) {
	var r Repo
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		var err error
		r, err = scanRepo(tx.QueryRowContext(ctx, `UPDATE repos SET `+set+` = ? WHERE id = ? RETURNING `+repoCols, arg, id))
		if errors.Is(err, sql.ErrNoRows) {
			return ErrNotFound
		}
		return err
	})
	return r, err
}

// UpdateRepoDefaultHarness は default_harness だけを書き換える。
func (s *Store) UpdateRepoDefaultHarness(ctx context.Context, id string, h protocol.HarnessKind) (Repo, error) {
	return s.updateRepo(ctx, id, "default_harness", h)
}

// UpdateRepoCloneState は clone_state だけを書き換える。
func (s *Store) UpdateRepoCloneState(ctx context.Context, id string, st protocol.RepoStatus) (Repo, error) {
	return s.updateRepo(ctx, id, "clone_state", st)
}

// CompleteRepoClone は clone の完了を 1 トランザクションで確定する。
// メインワークツリーのセッションを作り、clone_state を ready にする。
func (s *Store) CompleteRepoClone(ctx context.Context, repoID, branch, sessionID, path string, nowMs int64) (Repo, Session, error) {
	var repo Repo
	var sess Session
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		var err error
		if sess, err = insertSession(ctx, tx, repoID, branch, sessionID, path, nowMs); err != nil {
			return err
		}
		repo, err = scanRepo(tx.QueryRowContext(ctx, `UPDATE repos SET clone_state = ? WHERE id = ? RETURNING `+repoCols, protocol.RepoStatusReady, repoID))
		return err
	})
	return repo, sess, err
}

// DeleteRepo はリポジトリを消す。セッション以下は外部キーの連鎖で消える。あったら true。
func (s *Store) DeleteRepo(ctx context.Context, id string) (bool, error) {
	var n int64
	err := s.writeTx(ctx, func(tx *sql.Tx) error {
		res, err := tx.ExecContext(ctx, `DELETE FROM repos WHERE id = ?`, id)
		if err != nil {
			return err
		}
		n, err = res.RowsAffected()
		return err
	})
	return n > 0, err
}
