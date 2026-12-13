package claudecode

import (
	"path/filepath"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// listCommands は roots（ユーザーの設定ディレクトリ、プロジェクトの .claude の順）の
// commands/**/*.md とスキル（skills/<名前>/SKILL.md）をコマンドにする。名前が重なったら後の root が勝つ。
func listCommands(roots []string) []protocol.AiCommand {
	var set harness.CommandSet
	for _, root := range roots {
		set.AddMarkdownDir(filepath.Join(root, "commands"), "command", true)
		set.AddSkillsDir(filepath.Join(root, "skills"))
	}
	return set.List()
}
