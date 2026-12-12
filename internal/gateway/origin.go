package gateway

import (
	"net"
	"net/http"
	"strconv"
	"strings"
)

// checkOrigin は 05「共通」の Origin 検査。
//   - Origin が無ければ受け付ける（exe）
//   - あれば、Origin のホスト名とポートが Host と一致するときだけ受け付ける
//   - ポートが省かれていたらスキームの既定（http/ws=80、https/wss=443）で補って比べる
//   - スキーム自体は比べない（tailscale serve 経由だと Origin は https、ホストへは http で届く）
func checkOrigin(r *http.Request) bool {
	origins := r.Header.Values("Origin")
	if len(origins) == 0 {
		return true
	}
	if len(origins) > 1 {
		return false
	}
	defPort, oHost, oPort, ok := parseOrigin(origins[0])
	if !ok {
		return false
	}
	// net/http は Host ヘッダを r.Host に移す（重複していればリクエスト自体を断る）
	hHost, hPort, ok := parseAuthority(strings.TrimSpace(r.Host), defPort)
	if !ok {
		return false
	}
	return strings.EqualFold(oHost, hHost) && oPort == hPort
}

func defaultPort(scheme string) (int, bool) {
	switch strings.ToLower(scheme) {
	case "http", "ws":
		return 80, true
	case "https", "wss":
		return 443, true
	}
	return 0, false
}

// parseOrigin は `スキーム://ホスト[:ポート]` だけを受け付ける。パス・クエリ・userinfo・"null" は断る。
func parseOrigin(raw string) (defPort int, host string, port int, ok bool) {
	s := strings.TrimSpace(raw)
	scheme, rest, found := strings.Cut(s, "://")
	if !found || rest == "" || strings.ContainsAny(rest, "/?#@") {
		return 0, "", 0, false
	}
	defPort, ok = defaultPort(scheme)
	if !ok {
		return 0, "", 0, false
	}
	host, port, ok = parseAuthority(rest, defPort)
	return defPort, host, port, ok
}

// parseAuthority は `ホスト[:ポート]`（IPv6 は角括弧）を分ける。ポートを省けば defPort。
func parseAuthority(s string, defPort int) (string, int, bool) {
	if s == "" || strings.Contains(s, "@") {
		return "", 0, false
	}
	if strings.HasPrefix(s, "[") {
		end := strings.Index(s, "]")
		if end < 0 {
			return "", 0, false
		}
		host, rest := s[1:end], s[end+1:]
		if host == "" || net.ParseIP(host) == nil {
			return "", 0, false
		}
		if rest == "" {
			return host, defPort, true
		}
		p, ok := parsePort(strings.TrimPrefix(rest, ":"), strings.HasPrefix(rest, ":"))
		return host, p, ok
	}
	if strings.ContainsAny(s, "[]") {
		return "", 0, false
	}
	host, p, found := strings.Cut(s, ":")
	if host == "" {
		return "", 0, false
	}
	if !found {
		return host, defPort, true
	}
	port, ok := parsePort(p, true)
	return host, port, ok
}

func parsePort(s string, hadColon bool) (int, bool) {
	if !hadColon || s == "" {
		return 0, false
	}
	for _, c := range s {
		if c < '0' || c > '9' {
			return 0, false
		}
	}
	n, err := strconv.Atoi(s)
	if err != nil || n > 65535 {
		return 0, false
	}
	return n, true
}
