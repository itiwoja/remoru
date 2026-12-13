// Package webui は Web クライアントの静的配信（docs/design/05_api.md「HTTP（Web の配信）」）。
//   - GET / は index.html（no-cache）、GET /assets/* はハッシュ付きのファイル（immutable）、ほかは 404
//   - 認証はしない。操作はすべて WebSocket の conn.hello のあと
//   - gzip を受け付けるクライアントには、最初に圧縮しておいたものを返す
package webui

import (
	"bytes"
	"compress/gzip"
	"io/fs"
	"mime"
	"net/http"
	"path"
	"strconv"
	"strings"
	"sync"
)

// CSP は Content-Security-Policy の値。
const CSP = "default-src 'self'; connect-src 'self'; img-src 'self' data:"

const (
	cacheIndex = "no-cache"
	cacheAsset = "public, max-age=31536000, immutable"
)

// SecurityHeaders はすべての応答にセキュリティのヘッダを付ける。
func SecurityHeaders(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		h := w.Header()
		h.Set("Content-Security-Policy", CSP)
		h.Set("X-Content-Type-Options", "nosniff")
		h.Set("Referrer-Policy", "no-referrer")
		next.ServeHTTP(w, r)
	})
}

// contentType は拡張子から Content-Type を決める。Go の標準の表に無い .ttf などはここで補う。
func contentType(name string) string {
	switch strings.ToLower(path.Ext(name)) {
	case ".html", ".htm":
		return "text/html; charset=utf-8"
	case ".js", ".mjs":
		return "text/javascript; charset=utf-8"
	case ".css":
		return "text/css; charset=utf-8"
	case ".json", ".map":
		return "application/json; charset=utf-8"
	case ".svg":
		return "image/svg+xml"
	case ".ttf":
		return "font/ttf"
	case ".woff":
		return "font/woff"
	case ".woff2":
		return "font/woff2"
	case ".txt":
		return "text/plain; charset=utf-8"
	}
	if t := mime.TypeByExtension(path.Ext(name)); t != "" {
		return t
	}
	return "application/octet-stream"
}

type asset struct {
	body, gz []byte
	ctype    string
}

// Server は埋め込んだファイルを返す。ファイルは初めて使うときに読み、gzip も作っておく。
type Server struct {
	fsys  fs.FS
	mu    sync.Mutex
	cache map[string]*asset
}

// New は fsys（index.html と assets/ を持つ）を配る Server を作る。
func New(fsys fs.FS) *Server { return &Server{fsys: fsys, cache: map[string]*asset{}} }

// HasIndex は index.html があるか（web/dist を作り忘れていないか）を返す。
func (s *Server) HasIndex() bool {
	_, err := fs.Stat(s.fsys, "index.html")
	return err == nil
}

func (s *Server) load(name string) (*asset, bool) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if a, ok := s.cache[name]; ok {
		return a, a != nil
	}
	body, err := fs.ReadFile(s.fsys, name)
	if err != nil {
		s.cache[name] = nil
		return nil, false
	}
	a := &asset{body: body, ctype: contentType(name)}
	var buf bytes.Buffer
	zw, _ := gzip.NewWriterLevel(&buf, gzip.BestCompression)
	zw.Write(body)
	if zw.Close() == nil && buf.Len() < len(body) {
		a.gz = buf.Bytes()
	}
	s.cache[name] = a
	return a, true
}

// Register は GET / と GET /assets/ を mux に登録する。ほかのパスは mux の既定（404）に任せる。
func (s *Server) Register(mux *http.ServeMux) {
	mux.HandleFunc("GET /{$}", func(w http.ResponseWriter, r *http.Request) {
		s.serve(w, r, "index.html", cacheIndex)
	})
	mux.HandleFunc("GET /assets/{file...}", func(w http.ResponseWriter, r *http.Request) {
		f := r.PathValue("file")
		if f == "" || !fs.ValidPath(f) {
			http.NotFound(w, r)
			return
		}
		s.serve(w, r, "assets/"+f, cacheAsset)
	})
}

func (s *Server) serve(w http.ResponseWriter, r *http.Request, name, cache string) {
	a, ok := s.load(name)
	if !ok {
		http.NotFound(w, r)
		return
	}
	h := w.Header()
	h.Set("Content-Type", a.ctype)
	h.Set("Cache-Control", cache)
	h.Add("Vary", "Accept-Encoding")
	body := a.body
	if a.gz != nil && acceptsGzip(r.Header.Get("Accept-Encoding")) {
		h.Set("Content-Encoding", "gzip")
		body = a.gz
	}
	h.Set("Content-Length", strconv.Itoa(len(body)))
	w.WriteHeader(http.StatusOK)
	if r.Method != http.MethodHead {
		w.Write(body)
	}
}

// acceptsGzip は Accept-Encoding が gzip（か *）を q>0 で受け付けるかを見る。
func acceptsGzip(v string) bool {
	for part := range strings.SplitSeq(v, ",") {
		name, params, _ := strings.Cut(strings.TrimSpace(part), ";")
		name = strings.ToLower(strings.TrimSpace(name))
		if name != "gzip" && name != "*" {
			continue
		}
		q := 1.0
		for p := range strings.SplitSeq(params, ";") {
			k, val, _ := strings.Cut(strings.TrimSpace(p), "=")
			if strings.EqualFold(k, "q") {
				if f, err := strconv.ParseFloat(val, 64); err == nil {
					q = f
				}
			}
		}
		if q > 0 {
			return true
		}
	}
	return false
}
