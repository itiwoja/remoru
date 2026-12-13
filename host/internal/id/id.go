// Package id はホストで使う ID（repo_id・session_id・run_id は ULID。04「キー」）。
package id

import (
	"crypto/rand"
	"sync"
	"time"

	"github.com/oklog/ulid/v2"
)

var (
	mu      sync.Mutex
	entropy = ulid.Monotonic(rand.Reader, 0)
)

// New は新しい ULID（26 文字）を返す。同じミリ秒の中でも辞書順と作った順がそろう。
func New() string {
	mu.Lock()
	defer mu.Unlock()
	return ulid.MustNew(ulid.Timestamp(time.Now()), entropy).String()
}

// Valid はパスにつないでよい ID か（空・/・NUL・. と .. でない）を返す。
func Valid(s string) bool {
	if s == "" || s == "." || s == ".." {
		return false
	}
	for i := 0; i < len(s); i++ {
		if s[i] == '/' || s[i] == 0 {
			return false
		}
	}
	return true
}
