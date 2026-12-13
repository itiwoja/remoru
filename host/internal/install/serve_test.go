package install

import (
	"slices"
	"testing"
)

func TestServeConfigUse(t *testing.T) {
	const status = `{
		"TCP": {"443": {"HTTPS": true}, "8443": {"HTTPS": true}, "10000": {"TCPForward": "127.0.0.1:22"}},
		"Web": {
			"box.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:8123"}}},
			"box.ts.net:8443": {"Handlers": {"/": {"Proxy": "http://localhost:4649"}}}
		}
	}`
	c, ok := parseServeConfig(status)
	if !ok {
		t.Fatal("読めない")
	}
	for _, tc := range []struct {
		port int
		want portUse
	}{{443, portOther}, {8443, portOurs}, {10000, portOther}, {4443, portFree}} {
		if got := c.use(tc.port, 4649); got != tc.want {
			t.Errorf("%d: %v", tc.port, got)
		}
	}
	if got := c.freeServePort(4649); got != 4443 {
		t.Fatal(got)
	}
	empty, _ := parseServeConfig("{}")
	if empty.use(443, 4649) != portFree || empty.freeServePort(8443) != 10000 {
		t.Fatal("空の設定")
	}
	if _, ok := parseServeConfig("not json"); ok {
		t.Fatal("壊れた JSON を受け付けた")
	}
}

func TestProxiesTo(t *testing.T) {
	for proxy, want := range map[string]bool{
		"http://127.0.0.1:4649": true, "http://localhost:4649/": true, "127.0.0.1:4649": true,
		"http://127.0.0.1:46490": false, "https://127.0.0.1:4649": false, "http://10.0.0.1:4649": false,
		"http://127.0.0.1:4649/sub": false,
	} {
		if proxiesTo(proxy, 4649) != want {
			t.Errorf("%s", proxy)
		}
	}
}

func TestServedOrigins(t *testing.T) {
	const status = `{
		"TCP": {"443": {"HTTPS": true}, "8443": {"HTTPS": true}, "4650": {"HTTPS": true}, "80": {"HTTP": true}},
		"Web": {
			"box.ts.net:8443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:4649"}}},
			"box.ts.net:4650": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:4649"}}},
			"box.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:4649"}}},
			"box.ts.net:80": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:4649"}}}
		}
	}`
	got, ok := ServedOrigins(status, 4649)
	want := []string{"https://box.ts.net", "https://box.ts.net:4650", "https://box.ts.net:8443"}
	if !ok || !slices.Equal(got, want) {
		t.Fatal(got)
	}
	if got, ok := ServedOrigins("{}", 4649); !ok || len(got) != 0 {
		t.Fatal(got)
	}
	if _, ok := ServedOrigins("", 4649); ok {
		t.Fatal("空の出力を受け付けた")
	}
}

func TestServeCommand(t *testing.T) {
	if serveCommand(443, 4649) != "tailscale serve --bg 4649" ||
		serveCommand(8443, 4649) != "tailscale serve --bg --https=8443 http://127.0.0.1:4649" ||
		!slices.Equal(serveArgs(8443, 4649), []string{"serve", "--bg", "--https=8443", "http://127.0.0.1:4649"}) {
		t.Fatal("serve のコマンド")
	}
}
