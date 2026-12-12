package shell

import (
	"strings"
	"unicode/utf8"
)

// utf8Decoder は区切りで割れたマルチバイト文字を壊さずに文字列にする。不正なバイトは U+FFFD にする。
type utf8Decoder struct{ pending []byte }

func (d *utf8Decoder) push(p []byte) string {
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

// finish は残りを（不完全なら U+FFFD にして）出す。
func (d *utf8Decoder) finish() string {
	if len(d.pending) == 0 {
		return ""
	}
	s := strings.ToValidUTF8(string(d.pending), "�")
	d.pending = nil
	return s
}
