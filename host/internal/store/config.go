package store

import (
	"context"
	"database/sql"
	"encoding/json/v2"
	"errors"
	"fmt"

	"github.com/itiwoja/remoru/internal/protocol"
)

// LoadHostConfig は config の既知の名前を読む。知らない名前は読み飛ばす。
func (s *Store) LoadHostConfig(ctx context.Context) (HostConfig, error) {
	cfg := HostConfig{DefaultHarness: protocol.HarnessKindPi}
	rows, err := s.r.QueryContext(ctx, `SELECT name, value FROM config`)
	if err != nil {
		return cfg, err
	}
	defer rows.Close()
	for rows.Next() {
		var name, value string
		if err := rows.Scan(&name, &value); err != nil {
			return cfg, err
		}
		var target any
		switch name {
		case CfgReposRoot:
			target = &cfg.ReposRoot
		case CfgDefaultHarness:
			target = &cfg.DefaultHarness
		case CfgInstallDone:
			target = &cfg.InstallDone
		default:
			continue
		}
		if err := json.Unmarshal([]byte(value), target); err != nil {
			return cfg, fmt.Errorf("store: config %s: %w", name, err)
		}
	}
	return cfg, rows.Err()
}

// SaveHostConfig は既知の名前を 1 トランザクションで書く。ReposRoot が nil なら消す。
func (s *Store) SaveHostConfig(ctx context.Context, cfg HostConfig) error {
	put := func(tx *sql.Tx, name string, v any) error {
		b, err := json.Marshal(v)
		if err != nil {
			return err
		}
		_, err = tx.ExecContext(ctx, `INSERT INTO config (name, value) VALUES (?, ?)
			ON CONFLICT (name) DO UPDATE SET value = excluded.value`, name, string(b))
		return err
	}
	return s.writeTx(ctx, func(tx *sql.Tx) error {
		if cfg.ReposRoot == nil {
			if _, err := tx.ExecContext(ctx, `DELETE FROM config WHERE name = ?`, CfgReposRoot); err != nil {
				return err
			}
		} else if err := put(tx, CfgReposRoot, *cfg.ReposRoot); err != nil {
			return err
		}
		if cfg.DefaultHarness == "" {
			cfg.DefaultHarness = protocol.HarnessKindPi
		}
		return errors.Join(put(tx, CfgDefaultHarness, cfg.DefaultHarness), put(tx, CfgInstallDone, cfg.InstallDone))
	})
}
