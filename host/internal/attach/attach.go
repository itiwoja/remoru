// Package attach はチャットに添えた画像を、ハーネスが読めるファイルとして置く（01「チャット（AI）」）。
//
// 画像はデータディレクトリの attachments/<session_id>/ に保存し、ハーネスには本文の後ろの
// `[Attached image: <絶対パス>]` の行で渡す。どのハーネスも自分の読み取りの道具でそのファイルを見る。
package attach

import (
	"bytes"
	"encoding/base64"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/itiwoja/remoru/host/internal/id"
	"github.com/itiwoja/remoru/internal/protocol"
)

const (
	// MaxImages は 1 回の送信に添えられる画像の数。
	MaxImages = 4
	// MaxTotalBytes は 1 回の送信の画像の合計（デコード後）。受信の上限 13 MiB に base64 で収まる大きさ。
	MaxTotalBytes = 8 << 20
	// LinePrefix は本文の後ろに足す行の頭。Web はこの行を画像の札として出す。
	LinePrefix = "[Attached image: "
)

// ErrInvalid は画像の形式・件数・中身が不正なとき。
var ErrInvalid = errors.New("添付画像が不正です")

// 拡張子と、中身の先頭のバイト列
var kinds = map[string]struct {
	ext   string
	magic func([]byte) bool
}{
	"image/png":  {".png", func(b []byte) bool { return bytes.HasPrefix(b, []byte("\x89PNG\r\n\x1a\n")) }},
	"image/jpeg": {".jpg", func(b []byte) bool { return bytes.HasPrefix(b, []byte{0xff, 0xd8, 0xff}) }},
	"image/gif":  {".gif", func(b []byte) bool { return bytes.HasPrefix(b, []byte("GIF8")) }},
	"image/webp": {".webp", func(b []byte) bool {
		return len(b) >= 12 && string(b[:4]) == "RIFF" && string(b[8:12]) == "WEBP"
	}},
}

// Dir は添付の置き場所。ゼロ値（Root が空）では保存できない。
type Dir struct {
	Root string
}

// Save は画像を検査して sessionID の置き場所へ書き、絶対パスを並びのまま返す。
// 1 枚でも不正なら何も書かずに ErrInvalid を包んだエラーを返す。
func (d Dir) Save(sessionID string, images []protocol.ChatImage) ([]string, error) {
	if len(images) == 0 {
		return nil, nil
	}
	if len(images) > MaxImages {
		return nil, fmt.Errorf("%w: 画像は %d 枚までです", ErrInvalid, MaxImages)
	}
	if d.Root == "" || !id.Valid(sessionID) {
		return nil, errors.New("添付画像の置き場所がありません")
	}
	type item struct {
		data []byte
		ext  string
	}
	items := make([]item, 0, len(images))
	total := 0
	for i, im := range images {
		k, ok := kinds[im.MimeType]
		if !ok {
			return nil, fmt.Errorf("%w: %d 枚目の形式（%q）には対応していません", ErrInvalid, i+1, im.MimeType)
		}
		b, err := base64.StdEncoding.DecodeString(im.Data)
		if err != nil {
			return nil, fmt.Errorf("%w: %d 枚目の base64 を読めません", ErrInvalid, i+1)
		}
		if !k.magic(b) {
			return nil, fmt.Errorf("%w: %d 枚目の中身が %s ではありません", ErrInvalid, i+1, im.MimeType)
		}
		total += len(b)
		if total > MaxTotalBytes {
			return nil, fmt.Errorf("%w: 画像の合計が %d MiB を超えています", ErrInvalid, MaxTotalBytes>>20)
		}
		items = append(items, item{b, k.ext})
	}
	root, err := filepath.Abs(d.Root)
	if err != nil {
		return nil, err
	}
	dir := filepath.Join(root, sessionID)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, fmt.Errorf("添付画像の置き場所を作れません: %w", err)
	}
	paths := make([]string, 0, len(items))
	for _, it := range items {
		p := filepath.Join(dir, id.New()+it.ext)
		if err := os.WriteFile(p, it.data, 0o600); err != nil {
			for _, w := range paths {
				_ = os.Remove(w)
			}
			return nil, fmt.Errorf("添付画像を保存できません: %w", err)
		}
		paths = append(paths, p)
	}
	return paths, nil
}

// RemoveSession は sessionID の画像をすべて消す。無ければ何もしない。
func (d Dir) RemoveSession(sessionID string) error {
	if d.Root == "" || !id.Valid(sessionID) {
		return nil
	}
	return os.RemoveAll(filepath.Join(d.Root, sessionID))
}

// Prompt は本文の後ろに画像の行を足す。画像が無ければ本文のまま。
func Prompt(text string, paths []string) string {
	if len(paths) == 0 {
		return text
	}
	var b strings.Builder
	if text != "" {
		b.WriteString(text)
		b.WriteString("\n\n")
	}
	for i, p := range paths {
		if i > 0 {
			b.WriteByte('\n')
		}
		b.WriteString(LinePrefix)
		b.WriteString(p)
		b.WriteByte(']')
	}
	return b.String()
}
