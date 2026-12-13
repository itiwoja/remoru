package gitops

import (
	"math"
	"path/filepath"
	"strconv"
	"strings"
	"unicode"

	"github.com/itiwoja/remoru/internal/protocol"
)

// validateRepoURL は repo.add で受け付ける URL か確かめる。https://・ssh://・user@host:path（scp 形式）
// だけを許し、file://・ローカルパス・ext:: などは断る。allowLocal はテストでローカルの bare リポジトリを使うため。
func validateRepoURL(url string, allowLocal bool) bool {
	if url == "" || strings.HasPrefix(url, "-") {
		return false
	}
	for _, r := range url {
		if unicode.IsControl(r) || unicode.IsSpace(r) {
			return false
		}
	}
	if allowLocal && filepath.IsAbs(url) {
		return true
	}
	if strings.Contains(url, "::") {
		return false
	}
	lower := strings.ToLower(url)
	for _, scheme := range []string{"https://", "ssh://"} {
		if strings.HasPrefix(lower, scheme) {
			rest := url[len(scheme):]
			host := rest
			if i := strings.IndexAny(rest, "/?#"); i >= 0 {
				host = rest[:i]
			}
			return host != "" && !strings.HasPrefix(host, "-")
		}
	}
	if strings.Contains(lower, "://") {
		return false
	}
	userHost, path, ok := strings.Cut(url, ":")
	if !ok || strings.Contains(userHost, "/") || path == "" {
		return false
	}
	user, host, ok := strings.Cut(userHost, "@")
	return ok && user != "" && host != "" && !strings.Contains(host, "@") && !strings.HasPrefix(host, "-")
}

// validateBranchName は `git check-ref-format --branch` に近い規則でブランチ名を確かめる。
func validateBranchName(b string) bool {
	if b == "" || b == "@" || b == "HEAD" || strings.HasPrefix(b, "-") || strings.HasPrefix(b, "/") ||
		strings.HasSuffix(b, "/") || strings.HasSuffix(b, ".") || strings.Contains(b, "//") ||
		strings.Contains(b, "..") || strings.Contains(b, "@{") {
		return false
	}
	for _, r := range b {
		if r < 0x20 || r == 0x7f || strings.ContainsRune(" ~^:?*[\\", r) {
			return false
		}
	}
	for c := range strings.SplitSeq(b, "/") {
		if c == "" || strings.HasPrefix(c, ".") || strings.HasSuffix(c, ".lock") {
			return false
		}
	}
	return true
}

// extractRepoName は URL（かローカルパス）からリポジトリの表示名を取り出す。
func extractRepoName(url string) (string, bool) {
	t := strings.TrimRight(strings.TrimSpace(url), "/")
	if t == "" {
		return "", false
	}
	seg := t
	if i := strings.LastIndexAny(t, "/:"); i >= 0 {
		seg = t[i+1:]
	}
	name := strings.TrimSuffix(seg, ".git")
	if name == "" || name == "." || name == ".." || strings.ContainsRune(name, 0) {
		return "", false
	}
	return name, true
}

// parseCloneProgressLine は git clone --progress の stderr 1 行から段階と受信バイト数を読む。
func parseCloneProgressLine(line string) (protocol.ClonePhase, *uint64, bool) {
	t := strings.TrimSpace(line)
	if t == "" {
		return "", nil, false
	}
	containsAny := func(subs ...string) bool {
		for _, s := range subs {
			if strings.Contains(t, s) {
				return true
			}
		}
		return false
	}
	if containsAny("Updating files:", "Checking out files:", "Filtering content:", "ファイルを更新中:", "ファイルをチェックアウト中:") {
		return protocol.ClonePhaseCheckout, nil, true
	}
	if containsAny("Receiving objects:", "Enumerating objects:", "Counting objects:", "Compressing objects:", "Resolving deltas:", "remote:", "オブジェクトを受信中:") {
		return protocol.ClonePhaseReceiving, parseTransferredBytes(t), true
	}
	if strings.HasPrefix(t, "Cloning into ") || strings.Contains(t, "へ Clone しています") {
		return protocol.ClonePhaseConnecting, nil, true
	}
	return "", nil, false
}

// parseTransferredBytes は "Receiving objects: 50% (10/20), 1.50 MiB | 500.00 KiB/s" から受信バイト数を読む。
func parseTransferredBytes(line string) *uint64 {
	before, _, _ := strings.Cut(line, "|")
	tokens := strings.FieldsFunc(before, func(r rune) bool { return unicode.IsSpace(r) || r == ',' })
	units := map[string]float64{
		"bytes": 1, "B": 1, "KiB": 1 << 10, "MiB": 1 << 20, "GiB": 1 << 30,
		"KB": 1e3, "MB": 1e6, "GB": 1e9,
	}
	for i := 0; i+1 < len(tokens); i++ {
		v, err := strconv.ParseFloat(tokens[i], 64)
		if err != nil || math.IsInf(v, 0) || math.IsNaN(v) || v < 0 {
			continue
		}
		mult, ok := units[strings.TrimRight(tokens[i+1], ".")]
		if !ok {
			continue
		}
		n := uint64(math.Round(v * mult))
		return &n
	}
	return nil
}

func phaseRank(p protocol.ClonePhase) int {
	switch p {
	case protocol.ClonePhaseReceiving:
		return 1
	case protocol.ClonePhaseCheckout:
		return 2
	case protocol.ClonePhaseDone:
		return 3
	}
	return 0
}

// maxStderrLines は clone の失敗のために持っておく stderr の行数。
const maxStderrLines = 64

func pushLine(lines []string, line string) []string {
	if len(lines) >= maxStderrLines {
		lines = lines[1:]
	}
	return append(lines, line)
}

// cloneFailureReason は fatal:・error:・remote: の行を優先して失敗の理由にまとめる。
func cloneFailureReason(lines []string, exitCode int, signaled bool) string {
	var important []string
	for _, l := range lines {
		if strings.HasPrefix(l, "fatal:") || strings.HasPrefix(l, "error:") || strings.HasPrefix(l, "remote:") {
			important = append(important, l)
		}
	}
	if len(important) > 0 {
		return strings.Join(important, "\n")
	}
	if len(lines) > 0 {
		return strings.Join(lines, "\n")
	}
	if signaled {
		return "git clone がシグナルにより中断されました"
	}
	return "git clone が終了コード " + strconv.Itoa(exitCode) + " で失敗しました"
}
