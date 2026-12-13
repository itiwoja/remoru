package harness

import (
	"bufio"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"strings"

	"github.com/itiwoja/remoru/internal/protocol"
)

// Markdown のファイルで書くスラッシュコマンド（Claude Code のカスタムコマンド・Antigravity のワークフロー）と
// スキル（<名前>/SKILL.md）を集める。ハーネスの実装が置き場所を決めて使う。

// 説明を探すために読む先頭の上限
const maxHeadBytes = 16 * 1024

// CommandSet は名前で重ねながらコマンドを集める。同じ名前は後から足したものが勝つ。
type CommandSet struct {
	byName map[string]protocol.AiCommand
}

// AddMarkdownDir は dir の下の *.md をコマンドにする。サブディレクトリは `:` でつなぐ（nested が false なら直下だけ）。
func (c *CommandSet) AddMarkdownDir(dir, source string, nested bool) {
	_ = filepath.WalkDir(dir, func(path string, d fs.DirEntry, err error) error {
		if err != nil {
			return nil
		}
		if d.IsDir() {
			if !nested && path != dir {
				return filepath.SkipDir
			}
			return nil
		}
		if !strings.HasSuffix(d.Name(), ".md") {
			return nil
		}
		rel, err := filepath.Rel(dir, path)
		if err != nil {
			return nil
		}
		name := strings.ReplaceAll(strings.TrimSuffix(rel, ".md"), string(filepath.Separator), ":")
		c.add(protocol.AiCommand{Name: name, Description: MarkdownDescription(path), Source: source})
		return nil
	})
}

// AddSkillsDir は dir/<名前>/SKILL.md をスキルにする。
func (c *CommandSet) AddSkillsDir(dir string) {
	entries, _ := os.ReadDir(dir)
	for _, e := range entries {
		skill := filepath.Join(dir, e.Name(), "SKILL.md")
		if fi, err := os.Stat(skill); err != nil || fi.IsDir() {
			continue
		}
		c.add(protocol.AiCommand{Name: e.Name(), Description: MarkdownDescription(skill), Source: "skill"})
	}
}

func (c *CommandSet) add(cmd protocol.AiCommand) {
	if c.byName == nil {
		c.byName = map[string]protocol.AiCommand{}
	}
	c.byName[cmd.Name] = cmd
}

// List は名前の順に並べて返す。
func (c *CommandSet) List() []protocol.AiCommand {
	out := make([]protocol.AiCommand, 0, len(c.byName))
	for _, cmd := range c.byName {
		out = append(out, cmd)
	}
	slices.SortFunc(out, func(a, b protocol.AiCommand) int { return strings.Compare(a.Name, b.Name) })
	return out
}

// MarkdownDescription は frontmatter の description、無ければ本文の最初の行を返す。
func MarkdownDescription(path string) string {
	f, err := os.Open(path)
	if err != nil {
		return ""
	}
	defer f.Close()
	sc := bufio.NewScanner(io.LimitReader(f, maxHeadBytes))
	sc.Buffer(make([]byte, 0, 4096), maxHeadBytes)
	inFront := false
	first := true
	for sc.Scan() {
		line := strings.TrimSpace(sc.Text())
		if first {
			first = false
			if line == "---" {
				inFront = true
				continue
			}
		}
		if inFront {
			if line == "---" {
				inFront = false
				continue
			}
			if v, ok := strings.CutPrefix(line, "description:"); ok {
				return strings.Trim(strings.TrimSpace(v), `"'`)
			}
			continue
		}
		if line != "" {
			return strings.TrimSpace(strings.TrimLeft(line, "#"))
		}
	}
	return ""
}
