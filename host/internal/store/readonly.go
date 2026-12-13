package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"net/url"
)

var (
	// ErrReadOnly は読み取り専用で開いた DB に書こうとした。
	ErrReadOnly = errors.New("store: 読み取り専用で開いた DB には書けません")
	// ErrOlderSchema は DB の版がこのホストより古い（serve を起動すると移行される）。
	ErrOlderSchema = errors.New("store: DB の版が古いです。`remoru host serve` を一度起動して移行してください")
	// ErrNotRemoruDB は remoru の DB ではない（スキーマの版が 0）。
	ErrNotRemoruDB = errors.New("store: remoru の DB ではありません")
)

// OpenReadOnly は既にある DB を読み取り専用で開く（dump / export / verify と install の確認用）。
// WAL なので serve の稼働中でも開ける。ファイルは作らず、移行もしない。版がこのホストと
// 違えば ErrNewerSchema・ErrOlderSchema・ErrNotRemoruDB を返す。
//
// 接続は 1 つだけにする。読み取りトランザクションの中の読み取りは同じ時点の内容になる。
// `query_only` は付けない（`VACUUM INTO` が使えなくなる）。`mode=ro` で書き込みは断られる。
func OpenReadOnly(ctx context.Context, path string) (*Store, error) {
	q := url.Values{}
	q.Set("mode", "ro")
	q.Add("_pragma", "busy_timeout(5000)")
	r, err := sql.Open("sqlite", "file:"+(&url.URL{Path: path}).EscapedPath()+"?"+q.Encode())
	if err != nil {
		return nil, err
	}
	r.SetMaxOpenConns(1)
	s := &Store{r: r}
	if err := s.checkSchema(ctx); err != nil {
		r.Close()
		return nil, err
	}
	return s, nil
}

func (s *Store) checkSchema(ctx context.Context) error {
	v, err := s.SchemaVersion(ctx)
	if err != nil {
		return err
	}
	all, err := migrations()
	if err != nil {
		return err
	}
	switch {
	case v == 0:
		return ErrNotRemoruDB
	case v > len(all):
		return fmt.Errorf("%w（DB の版 %d・このホストの版 %d）", ErrNewerSchema, v, len(all))
	case v < len(all):
		return fmt.Errorf("%w（DB の版 %d・このホストの版 %d）", ErrOlderSchema, v, len(all))
	}
	return nil
}
