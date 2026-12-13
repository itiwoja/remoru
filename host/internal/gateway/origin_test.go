package gateway

import (
	"net/http"
	"testing"
)

func TestCheckOrigin(t *testing.T) {
	cases := []struct {
		origin, host string
		noOrigin     bool
		want         bool
	}{
		{noOrigin: true, host: "127.0.0.1:4649", want: true},
		{origin: "http://127.0.0.1:4649", host: "127.0.0.1:4649", want: true},
		{origin: "https://dev.tailnet.ts.net", host: "dev.tailnet.ts.net", want: true},
		{origin: "https://127.0.0.1:4649", host: "127.0.0.1:4649", want: true},
		{origin: "https://DEV.Tailnet.TS.NET", host: "dev.tailnet.ts.net", want: true},
		{origin: "https://[::1]:4649", host: "[::1]:4649", want: true},
		{origin: "https://evil.example:4649", host: "127.0.0.1:4649"},
		{origin: "http://127.0.0.1:9999", host: "127.0.0.1:4649"},
		{origin: "http://127.0.0.1", host: "127.0.0.1:4649"},
		{origin: "null", host: "127.0.0.1:4649"},
		{origin: "", host: "127.0.0.1:4649"},
		{origin: "http://127.0.0.1:4649/path", host: "127.0.0.1:4649"},
		{origin: "http://127.0.0.1:4649/", host: "127.0.0.1:4649"},
		{origin: "http://127.0.0.1:4649?q=1", host: "127.0.0.1:4649"},
		{origin: "http://user@127.0.0.1:4649", host: "127.0.0.1:4649"},
		{origin: "ftp://127.0.0.1:4649", host: "127.0.0.1:4649"},
		{origin: "http://127.0.0.1:", host: "127.0.0.1:80"},
		{origin: "http://127.0.0.1:99999", host: "127.0.0.1:99999"},
		{origin: "http://127.0.0.1:4649", host: ""},
		{origin: "https://x.ts.net", host: "x.ts.net", want: true},
		{origin: "http://a", host: "a:80", want: true},
		{origin: "http://a:80", host: "a", want: true},
		{origin: "https://example.com:443", host: "example.com", want: true},
		{origin: "https://example.com", host: "example.com:443", want: true},
		{origin: "ws://a", host: "a:80", want: true},
		{origin: "wss://a:443", host: "a", want: true},
		{origin: "http://[::1]", host: "[::1]:80", want: true},
		{origin: "http://a:4649", host: "a:4649", want: true},
	}
	for _, c := range cases {
		r, _ := http.NewRequest("GET", "http://x/remoru", nil)
		r.Host = c.host
		if !c.noOrigin {
			r.Header.Set("Origin", c.origin)
		}
		if got := checkOrigin(r); got != c.want {
			t.Errorf("Origin %q / Host %q = %v, want %v", c.origin, c.host, got, c.want)
		}
	}
	r, _ := http.NewRequest("GET", "http://x/remoru", nil)
	r.Host = "a"
	r.Header.Add("Origin", "http://a")
	r.Header.Add("Origin", "http://a")
	if checkOrigin(r) {
		t.Error("duplicate Origin must be rejected")
	}
}
