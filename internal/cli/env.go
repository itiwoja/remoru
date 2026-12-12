// Package cli は `remoru host` の各コマンド（docs/design/03_architecture.md「CLI」）。
package cli

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"log/slog"
	"net/netip"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
)

// 環境変数（03「配置」）。
const (
	EnvPort     = "REMORU_PORT"
	EnvDataDir  = "REMORU_DATA_DIR"
	EnvLogLevel = "REMORU_LOG_LEVEL"

	DefaultPort = 4649
	DBFileName  = "remoru.db"
)

// Env は環境変数の読み口（テストで差し替える）。
type Env func(string) string

// Port は REMORU_PORT（空なら 4649）。
func (e Env) Port() (int, error) {
	raw := strings.TrimSpace(e(EnvPort))
	if raw == "" {
		return DefaultPort, nil
	}
	p, err := strconv.ParseUint(raw, 10, 16)
	if err != nil {
		return 0, fmt.Errorf("%s の値が正しくありません: %q", EnvPort, raw)
	}
	return int(p), nil
}

// DataDir は REMORU_DATA_DIR（空なら ~/.local/share/remoru）。
func (e Env) DataDir() (string, error) {
	if d := e(EnvDataDir); d != "" {
		return d, nil
	}
	home := e("HOME")
	if home == "" {
		return "", errors.New("HOME が設定されていないためデータディレクトリを決められません")
	}
	return filepath.Join(home, ".local", "share", "remoru"), nil
}

// LogLevel は REMORU_LOG_LEVEL（debug / info / warn / error。既定は info）。
func (e Env) LogLevel() slog.Level {
	var l slog.Level
	if l.UnmarshalText([]byte(strings.TrimSpace(e(EnvLogLevel)))) != nil {
		return slog.LevelInfo
	}
	return l
}

// tailscaleIPv4s は `tailscale ip -4` のうち 100.64.0.0/10 のもの。tailscale が無ければ空。
func tailscaleIPv4s() []netip.Addr {
	out, err := exec.Command("tailscale", "ip", "-4").Output()
	if err != nil {
		return nil
	}
	return parseTailscaleIPs(string(out))
}

var cgnat = netip.MustParsePrefix("100.64.0.0/10")

func parseTailscaleIPs(out string) []netip.Addr {
	var ips []netip.Addr
	for line := range strings.Lines(out) {
		ip, err := netip.ParseAddr(strings.TrimSpace(line))
		if err == nil && ip.Is4() && cgnat.Contains(ip) {
			ips = append(ips, ip)
		}
	}
	return ips
}

// webOriginFromStatus は `tailscale status --json` の Self.DNSName から https://<DNS 名> を作る。
func webOriginFromStatus(b []byte) (string, bool) {
	var st struct {
		Self struct {
			DNSName string
		}
	}
	if json.Unmarshal(b, &st) != nil {
		return "", false
	}
	name := strings.TrimRight(st.Self.DNSName, ".")
	if name == "" {
		return "", false
	}
	return "https://" + name, true
}

// webOrigin は token --link の入口を探す（テストで差し替える）。
var webOrigin = tailscaleWebOrigin

func tailscaleWebOrigin() (string, bool) {
	out, err := exec.Command("tailscale", "status", "--json").Output()
	if err != nil {
		return "", false
	}
	return webOriginFromStatus(out)
}

func localOrigin(port int) string { return "http://127.0.0.1:" + strconv.Itoa(port) }

func tokenLink(origin, tok string) string { return origin + "/#t=" + tok }

// OSEnv は実際の環境変数。
var OSEnv Env = os.Getenv
