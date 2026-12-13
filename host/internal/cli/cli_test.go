package cli

import (
	"bytes"
	"context"
	"encoding/json/v2"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"testing/fstest"
	"time"

	"github.com/coder/websocket"

	"github.com/itiwoja/remoru/host/internal/gateway"
	"github.com/itiwoja/remoru/host/internal/store"
	"github.com/itiwoja/remoru/host/internal/token"
	"github.com/itiwoja/remoru/host/internal/webui"
	"github.com/itiwoja/remoru/internal/protocol"
)

func envOf(m map[string]string) Env { return func(k string) string { return m[k] } }

func TestEnv(t *testing.T) {
	e := envOf(map[string]string{"HOME": "/home/u"})
	if p, err := e.Port(); err != nil || p != 4649 {
		t.Fatal(p, err)
	}
	if d, _ := e.DataDir(); d != "/home/u/.local/share/remoru" {
		t.Fatal(d)
	}
	if e.LogLevel() != slog.LevelInfo {
		t.Fatal("default level")
	}
	e = envOf(map[string]string{EnvPort: " 8080 ", EnvDataDir: "/d", EnvLogLevel: "debug"})
	if p, _ := e.Port(); p != 8080 {
		t.Fatal(p)
	}
	if d, _ := e.DataDir(); d != "/d" {
		t.Fatal(d)
	}
	if e.LogLevel() != slog.LevelDebug {
		t.Fatal("debug")
	}
	for _, bad := range []string{"x", "70000", "-1"} {
		if _, err := envOf(map[string]string{EnvPort: bad}).Port(); err == nil {
			t.Errorf("port %q accepted", bad)
		}
	}
	if _, err := envOf(nil).DataDir(); err == nil {
		t.Error("no HOME should fail")
	}
}

func TestParseTailscaleIPs(t *testing.T) {
	got := parseTailscaleIPs("100.101.102.103\n192.168.0.1\n100.128.0.1\nfd7a::1\n100.64.0.1\n")
	if len(got) != 2 || got[0].String() != "100.101.102.103" || got[1].String() != "100.64.0.1" {
		t.Fatal(got)
	}
}

func TestLinks(t *testing.T) {
	if localOrigin(4649) != "http://127.0.0.1:4649" || tokenLink("https://a.ts.net", "tok") != "https://a.ts.net/#t=tok" {
		t.Fatal("links")
	}
}

func runToken(t *testing.T, dir string, args ...string) (int, string, string) {
	var out, errOut bytes.Buffer
	code := Token(args, envOf(map[string]string{EnvDataDir: dir}), &out, &errOut)
	return code, strings.TrimSpace(out.String()), errOut.String()
}

func TestTokenCommand(t *testing.T) {
	orig := servedOrigins
	servedOrigins = func(int) ([]string, bool) { return nil, false }
	defer func() { servedOrigins = orig }()
	dir := filepath.Join(t.TempDir(), "data")
	code, first, _ := runToken(t, dir)
	if code != 0 || len(first) != 43 {
		t.Fatalf("show: %d %q", code, first)
	}
	if _, again, _ := runToken(t, dir, "--show"); again != first {
		t.Fatal("show must be stable")
	}
	_, link, stderr := runToken(t, dir, "--link")
	if link != "http://127.0.0.1:4649/#t="+first || !strings.Contains(stderr, "人に送らない") {
		t.Fatalf("link %q %q", link, stderr)
	}
	_, second, _ := runToken(t, dir, "--reissue")
	if second == first || len(second) != 43 {
		t.Fatal("reissue")
	}
	if code, out, _ := runToken(t, dir, "--revoke"); code != 0 || out != "" {
		t.Fatal("revoke")
	}
	if code, out, stderr := runToken(t, dir); code != 1 || out != "" || !strings.Contains(stderr, "失効済み") {
		t.Fatalf("show after revoke: %d %q %q", code, out, stderr)
	}
	if code, _, _ := runToken(t, dir, "--show", "--link"); code != 2 {
		t.Fatal("two flags")
	}
	if code, _, _ := runToken(t, dir, "extra"); code != 2 {
		t.Fatal("extra arg")
	}
}

// TestTokenLinkUsesServedPort は token --link が tailscale serve で公開している HTTPS のポートのリンクを出すことを確かめる。
func TestTokenLinkUsesServedPort(t *testing.T) {
	orig := servedOrigins
	defer func() { servedOrigins = orig }()
	dir := filepath.Join(t.TempDir(), "data")
	_, tok, _ := runToken(t, dir)

	var gotPort int
	servedOrigins = func(p int) ([]string, bool) { gotPort = p; return []string{"https://box.ts.net:8443"}, true }
	if _, link, _ := runToken(t, dir, "--link"); link != "https://box.ts.net:8443/#t="+tok || gotPort != 4649 {
		t.Fatalf("%q port=%d", link, gotPort)
	}

	// 読めたが公開していない：ローカルのリンクに、公開していない旨を添える
	servedOrigins = func(int) ([]string, bool) { return nil, true }
	if _, link, stderr := runToken(t, dir, "--link"); link != "http://127.0.0.1:4649/#t="+tok || !strings.Contains(stderr, "公開していない") {
		t.Fatalf("%q %q", link, stderr)
	}
}

// TestHandlerServesWebAndWebSocket は serve と同じ組み立てで、配信と接続が同じポートで動くことを確かめる。
func TestHandlerServesWebAndWebSocket(t *testing.T) {
	st, err := store.Open(context.Background(), filepath.Join(t.TempDir(), DBFileName))
	if err != nil {
		t.Fatal(err)
	}
	defer st.Close()
	gw, _ := gateway.New(st, token.Token("tok"), gateway.DefaultConfig("1.2.3"), nil)
	ui := webui.New(fstest.MapFS{"index.html": {Data: []byte("<html>")}})
	srv := httptest.NewServer(Handler(gw, ui))
	defer srv.Close()

	resp, err := http.Get(srv.URL + "/")
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(resp.Body)
	resp.Body.Close()
	if string(body) != "<html>" || resp.Header.Get("Content-Security-Policy") != webui.CSP {
		t.Fatalf("index %q %v", body, resp.Header)
	}
	if resp, _ := http.Post(srv.URL+"/remoru", "text/plain", nil); resp.StatusCode != http.StatusMethodNotAllowed {
		t.Fatalf("POST /remoru = %d", resp.StatusCode)
	}

	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	ws, _, err := websocket.Dial(ctx, "ws"+strings.TrimPrefix(srv.URL, "http")+gateway.Path, nil)
	if err != nil {
		t.Fatal(err)
	}
	defer ws.CloseNow()
	data, _ := json.Marshal(protocol.ConnHello{Token: "tok", ClientVersion: "1", ClientOs: protocol.ClientOsWeb})
	raw, _ := json.Marshal(protocol.Envelope{V: 1, ID: "c-1", Type: "conn.hello", Data: data})
	ws.Write(ctx, websocket.MessageText, raw)
	_, b, err := ws.Read(ctx)
	if err != nil {
		t.Fatal(err)
	}
	var env protocol.Envelope
	json.Unmarshal(b, &env)
	if env.Type != "conn.welcome" {
		t.Fatalf("got %s", b)
	}
}
