package install

import (
	"errors"
	"fmt"
	"strings"
)

const (
	// UnitPath は systemd の unit を置く場所。
	UnitPath = "/etc/systemd/system/remoru.service"
	// UnitName は unit の名前。
	UnitName = "remoru.service"
)

// quoteUnit は systemd の引用規則に合わせて `"` と `\` をエスケープし、`%`（specifier）を `%%` にする。
func quoteUnit(s string) string {
	return strings.NewReplacer(`\`, `\\`, `"`, `\"`, `%`, `%%`).Replace(s)
}

// unitText は unit の中身（03「配置」）。User=<実行者>、Environment=PATH=（実行者のログインシェルの PATH）、
// 指定があれば REMORU_PORT / REMORU_DATA_DIR、ExecStart=<実行ファイル> host serve、Restart=on-failure。
// port が 0・dataDir が空なら書かない。
func unitText(user, executable, path string, port int, dataDir string) (string, error) {
	for _, v := range []string{user, executable, path, dataDir} {
		if hasControlChars(v) {
			return "", errors.New("unit に書く値に改行などの制御文字が含まれています")
		}
	}
	var b strings.Builder
	fmt.Fprintf(&b, "[Unit]\nDescription=Remoru Host\nAfter=network.target\n\n[Service]\nUser=%s\nEnvironment=\"PATH=%s\"\n",
		quoteUnit(user), quoteUnit(path))
	if port != 0 {
		fmt.Fprintf(&b, "Environment=\"REMORU_PORT=%d\"\n", port)
	}
	if dataDir != "" {
		fmt.Fprintf(&b, "Environment=\"REMORU_DATA_DIR=%s\"\n", quoteUnit(dataDir))
	}
	// ExecStart では `$` も展開されるので `$$` にする
	exec := strings.ReplaceAll(quoteUnit(executable), "$", "$$")
	fmt.Fprintf(&b, "ExecStart=\"%s\" host serve\nRestart=on-failure\n\n[Install]\nWantedBy=multi-user.target\n", exec)
	return b.String(), nil
}
