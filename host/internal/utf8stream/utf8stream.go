// Package utf8stream は、区切りで割れて届くバイト列を UTF-8 の文字列にする。
package utf8stream

import (
	"strings"
	"unicode/utf8"
)

// Decoder は区切りで割れたマルチバイト文字を壊さずに文字列にする。不正なバイトは U+FFFD にする。
type Decoder struct{ pending []byte }

// Push は p を足し、文字として確定した分を返す。末尾の途中の文字は次の Push まで持ち越す。
func (d *Decoder) Push(p []byte) string {
	d.pending = append(d.pending, p...)
	var b strings.Builder
	i := 0
	for i < len(d.pending) {
		r, size := utf8.DecodeRune(d.pending[i:])
		if r == utf8.RuneError && size <= 1 {
			if !utf8.FullRune(d.pending[i:]) {
				break // 末尾が途中の文字なので次を待つ
			}
			b.WriteRune(utf8.RuneError)
			i++
			continue
		}
		b.Write(d.pending[i : i+size])
		i += size
	}
	d.pending = append(d.pending[:0], d.pending[i:]...)
	return b.String()
}

// Finish は持ち越した残りを（不完全なら U+FFFD にして）出し、空に戻す。
func (d *Decoder) Finish() string {
	if len(d.pending) == 0 {
		return ""
	}
	s := strings.ToValidUTF8(string(d.pending), "�")
	d.pending = nil
	return s
}
