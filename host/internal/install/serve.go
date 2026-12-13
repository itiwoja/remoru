package install

import (
	"encoding/json/v2"
	"fmt"
	"net"
	"net/url"
	"slices"
	"strconv"
	"strings"
)

// DefaultServePort は tailscale serve で公開する HTTPS のポートの既定。
const DefaultServePort = 443

// serveConfig は `tailscale serve status --json`（ipn.ServeConfig）のうち、使うところだけ。
// TCP のキーはポート番号、Web のキーは `<DNS 名>:<ポート>`。
type serveConfig struct {
	TCP map[string]struct {
		HTTPS      bool
		TCPForward string
	}
	Web map[string]struct {
		Handlers map[string]struct{ Proxy string }
	}
}

func parseServeConfig(s string) (serveConfig, bool) {
	var c serveConfig
	if json.Unmarshal([]byte(strings.TrimSpace(s)), &c) != nil {
		return serveConfig{}, false
	}
	return c, true
}

// proxiesTo は Proxy の値が http://127.0.0.1:<port>（localhost も可）を指すか。
// `tailscale serve --bg <port>` は http://127.0.0.1:<port> を書く。
func proxiesTo(proxy string, port int) bool {
	if !strings.Contains(proxy, "://") {
		proxy = "http://" + proxy
	}
	u, err := url.Parse(proxy)
	if err != nil || u.Scheme != "http" || (u.Path != "" && u.Path != "/") {
		return false
	}
	h := u.Hostname()
	return (h == "127.0.0.1" || h == "localhost") && u.Port() == strconv.Itoa(port)
}

type portUse int

const (
	portFree  portUse = iota // 何も公開していない（`/` が空いている）
	portOurs                 // `/` が Remoru（127.0.0.1:<port>）を指している
	portOther                // `/` か TCP の転送に、ほかのサービスが使っている
)

// use は HTTPS のポート httpsPort の `/` の使われ方。
func (c serveConfig) use(httpsPort, localPort int) portUse {
	key := strconv.Itoa(httpsPort)
	if tcp, ok := c.TCP[key]; ok && tcp.TCPForward != "" {
		return portOther
	}
	for hp, web := range c.Web {
		if _, p, err := net.SplitHostPort(hp); err != nil || p != key {
			continue
		}
		if h, ok := web.Handlers["/"]; ok {
			if proxiesTo(h.Proxy, localPort) {
				return portOurs
			}
			return portOther
		}
	}
	return portFree
}

// freeServePort は httpsPort の代わりに案内する空いたポート。見つからなければ 0。
// 待ち受けのポート（serve は Tailscale の IPv4 でも待ち受ける）とは重ねない。
func (c serveConfig) freeServePort(localPort int) int {
	for _, p := range []int{8443, 10000, 4443, 9443} {
		if p != localPort && c.use(p, localPort) == portFree {
			return p
		}
	}
	return 0
}

// ServedOrigins は `tailscale serve status --json` から、`/` を 127.0.0.1:<localPort> へ
// 転送している入口（https://<DNS 名>[:<ポート>]）を返す。443 番を先に、あとはポートの小さい順。
func ServedOrigins(status string, localPort int) ([]string, bool) {
	c, ok := parseServeConfig(status)
	if !ok {
		return nil, false
	}
	type entry struct {
		host string
		port int
	}
	var es []entry
	for hp, web := range c.Web {
		h, p, err := net.SplitHostPort(hp)
		n, perr := strconv.Atoi(p)
		if err != nil || perr != nil || h == "" {
			continue
		}
		if tcp, ok := c.TCP[p]; ok && !tcp.HTTPS {
			continue // HTTP だけの公開は通知・コピーが使えないので案内しない
		}
		if hd, ok := web.Handlers["/"]; ok && proxiesTo(hd.Proxy, localPort) {
			es = append(es, entry{h, n})
		}
	}
	slices.SortFunc(es, func(a, b entry) int {
		if (a.port == DefaultServePort) != (b.port == DefaultServePort) {
			if a.port == DefaultServePort {
				return -1
			}
			return 1
		}
		if a.port != b.port {
			return a.port - b.port
		}
		return strings.Compare(a.host, b.host)
	})
	var out []string
	for _, e := range es {
		out = append(out, httpsOrigin(e.host, e.port))
	}
	return out, true
}

// httpsOrigin は https://<host>（443 以外なら :<port> を付ける）。
func httpsOrigin(host string, port int) string {
	if port == DefaultServePort {
		return "https://" + host
	}
	return fmt.Sprintf("https://%s:%d", host, port)
}

// serveCommand は HTTPS のポート servePort で 127.0.0.1:<port> を公開するコマンド（sudo は付けない）。
func serveCommand(servePort, port int) string {
	if servePort == DefaultServePort {
		return fmt.Sprintf("tailscale serve --bg %d", port)
	}
	return fmt.Sprintf("tailscale serve --bg --https=%d http://127.0.0.1:%d", servePort, port)
}

func serveArgs(servePort, port int) []string {
	return strings.Fields(serveCommand(servePort, port))[1:]
}
