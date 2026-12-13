package webui

import (
	"bytes"
	"compress/gzip"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"testing/fstest"
)

var index = strings.Repeat("<!doctype html><title>remoru</title>", 50)

func handler() http.Handler {
	fsys := fstest.MapFS{
		"index.html":        {Data: []byte(index)},
		"assets/app-abc.js": {Data: []byte(strings.Repeat("console.log(1);", 100))},
		"assets/font.ttf":   {Data: []byte{0, 1, 0, 0}},
		"assets/sub/x.css":  {Data: []byte("a{}")},
		"secret.txt":        {Data: []byte("no")},
	}
	mux := http.NewServeMux()
	New(fsys).Register(mux)
	return SecurityHeaders(mux)
}

func get(t *testing.T, h http.Handler, path string, hdr map[string]string) *http.Response {
	t.Helper()
	r := httptest.NewRequest("GET", path, nil)
	for k, v := range hdr {
		r.Header.Set(k, v)
	}
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	return w.Result()
}

func TestIndexAndAssets(t *testing.T) {
	h := handler()
	resp := get(t, h, "/", nil)
	body, _ := io.ReadAll(resp.Body)
	if resp.StatusCode != 200 || string(body) != index {
		t.Fatalf("/ = %d", resp.StatusCode)
	}
	if got := resp.Header.Get("Cache-Control"); got != "no-cache" {
		t.Errorf("index cache = %q", got)
	}
	if got := resp.Header.Get("Content-Type"); got != "text/html; charset=utf-8" {
		t.Errorf("index type = %q", got)
	}
	for _, c := range []struct{ path, ctype string }{
		{"/assets/app-abc.js", "text/javascript; charset=utf-8"},
		{"/assets/font.ttf", "font/ttf"},
		{"/assets/sub/x.css", "text/css; charset=utf-8"},
	} {
		resp := get(t, h, c.path, nil)
		if resp.StatusCode != 200 || resp.Header.Get("Content-Type") != c.ctype {
			t.Errorf("%s = %d %q", c.path, resp.StatusCode, resp.Header.Get("Content-Type"))
		}
		if got := resp.Header.Get("Cache-Control"); got != "public, max-age=31536000, immutable" {
			t.Errorf("%s cache = %q", c.path, got)
		}
	}
}

func TestOtherPathsAre404WithSecurityHeaders(t *testing.T) {
	h := handler()
	// /assets/../secret.txt は ServeMux が /secret.txt へ転送し、そこで 404 になる
	if resp := get(t, h, "/assets/../secret.txt", nil); resp.StatusCode == 200 {
		t.Error("path traversal served a file")
	}
	for _, p := range []string{"/secret.txt", "/index.html", "/assets/", "/assets/missing.js", "/nope"} {
		resp := get(t, h, p, nil)
		if resp.StatusCode != 404 {
			t.Errorf("%s = %d", p, resp.StatusCode)
		}
		if resp.Header.Get("Content-Security-Policy") != CSP {
			t.Errorf("%s: no CSP", p)
		}
	}
}

func TestSecurityHeaders(t *testing.T) {
	resp := get(t, handler(), "/", nil)
	want := map[string]string{
		"Content-Security-Policy": "default-src 'self'; connect-src 'self'; img-src 'self' data:",
		"X-Content-Type-Options":  "nosniff",
		"Referrer-Policy":         "no-referrer",
	}
	for k, v := range want {
		if got := resp.Header.Get(k); got != v {
			t.Errorf("%s = %q", k, got)
		}
	}
}

func TestGzip(t *testing.T) {
	h := handler()
	resp := get(t, h, "/", map[string]string{"Accept-Encoding": "br, gzip"})
	if resp.Header.Get("Content-Encoding") != "gzip" || !strings.Contains(resp.Header.Get("Vary"), "Accept-Encoding") {
		t.Fatalf("headers = %v", resp.Header)
	}
	zr, err := gzip.NewReader(resp.Body)
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(zr)
	if string(body) != index {
		t.Fatal("gzip body mismatch")
	}
	if resp := get(t, h, "/", map[string]string{"Accept-Encoding": "gzip;q=0"}); resp.Header.Get("Content-Encoding") != "" {
		t.Error("q=0 must not be compressed")
	}
	if resp := get(t, h, "/", nil); resp.Header.Get("Content-Encoding") != "" {
		t.Error("no Accept-Encoding must not be compressed")
	}
	// 小さすぎて縮まないものはそのまま
	resp = get(t, h, "/assets/sub/x.css", map[string]string{"Accept-Encoding": "gzip"})
	body, _ = io.ReadAll(resp.Body)
	if resp.Header.Get("Content-Encoding") != "" || !bytes.Equal(body, []byte("a{}")) {
		t.Error("tiny file should be sent as is")
	}
}

func TestHasIndex(t *testing.T) {
	if !New(fstest.MapFS{"index.html": {}}).HasIndex() || New(fstest.MapFS{}).HasIndex() {
		t.Fatal("HasIndex")
	}
}
