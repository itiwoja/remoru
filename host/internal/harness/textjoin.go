package harness

// TextJoiner は、別々の本文のブロック（応答の中の別の段・別の応答）から届いた本文の間に空行を入れる。
// ハーネスは本文を差分で送り、Web は届いた順に 1 つの Markdown へつなぐので、
// ブロックの境目で前の文と次の文が 1 つの段落にくっつかないようにする。
type TextJoiner struct {
	last    string
	started bool
}

// Text はブロック block の本文の差分 t を返す。前に別のブロックの本文を送っていれば、先頭に空行を足す。
func (j *TextJoiner) Text(block, t string) string {
	if j.started && block != j.last {
		t = "\n\n" + t
	}
	j.last, j.started = block, true
	return t
}
