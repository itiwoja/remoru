package harness

import (
	"bytes"
	"crypto/rand"
	"encoding/hex"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"unicode"
)

// DefaultSigninExpiresIn は認証 URL の有効期限が出力から取れないときの秒数（10 分）。
const DefaultSigninExpiresIn = 600

// ValidateToken はトークンの前後の空白を除いて確かめる。エラー文にトークンは入れない。
func ValidateToken(raw string) (string, error) {
	t := strings.TrimSpace(raw)
	if t == "" {
		return "", Errorf(KindInvalidParam, "トークンが空です")
	}
	if strings.ContainsAny(t, "\x00\r\n") {
		return "", Errorf(KindInvalidParam, "トークンに制御文字を含めることはできません")
	}
	return t, nil
}

// ValidateProvider はプロバイダ ID を確かめる（CLI 引数・ファイルのキーに使ってよい形か）。
func ValidateProvider(raw string) (string, error) {
	p := strings.TrimSpace(raw)
	if p == "" {
		return "", Errorf(KindInvalidParam, "provider が空です")
	}
	if strings.HasPrefix(p, "-") || strings.Contains(p, "..") || strings.ContainsAny(p, "/\\") ||
		strings.ContainsFunc(p, func(r rune) bool { return unicode.IsSpace(r) || unicode.IsControl(r) }) {
		return "", Errorf(KindInvalidParam, "provider の形式が不正です")
	}
	return p, nil
}

// LooksLikeOAuthCode は `ai.signin.token` の値が API キーではなく、
// 手動の認証コード（`code#state`・`code=` を含むコールバック URL）に見えるか。
func LooksLikeOAuthCode(raw string) bool {
	t := strings.TrimSpace(raw)
	if t == "" || strings.ContainsFunc(t, isSpace) {
		return false
	}
	if code, state, ok := strings.Cut(t, "#"); ok && code != "" && state != "" && !strings.Contains(state, "#") {
		return true
	}
	if (strings.HasPrefix(t, "https://") || strings.HasPrefix(t, "http://")) &&
		(strings.Contains(t, "?code=") || strings.Contains(t, "&code=")) {
		return true
	}
	return strings.Contains(t, "code=") && strings.Contains(t, "state=")
}

func isSpace(r rune) bool {
	switch r {
	case ' ', '\t', '\n', '\v', '\f', '\r', 0x85, 0xa0, 0x1680, 0x2028, 0x2029, 0x202f, 0x205f, 0x3000:
		return true
	}
	return r >= 0x2000 && r <= 0x200a
}

// StripANSI は ANSI のエスケープ（CSI・OSC）を取り除く。
func StripANSI(s string) string {
	var b strings.Builder
	for i := 0; i < len(s); {
		if s[i] != 0x1b {
			b.WriteByte(s[i])
			i++
			continue
		}
		switch {
		case i+1 < len(s) && s[i+1] == '[':
			i += 2
			for i < len(s) && (s[i] < 0x40 || s[i] > 0x7e) {
				i++
			}
			if i < len(s) {
				i++
			}
		case i+1 < len(s) && s[i+1] == ']':
			i += 2
			for i < len(s) {
				if s[i] == 0x07 {
					i++
					break
				}
				if s[i] == 0x1b && i+1 < len(s) && s[i+1] == '\\' {
					i += 2
					break
				}
				i++
			}
		default:
			i++
		}
	}
	return b.String()
}

// ExtractAuthURL は出力から最初の https:// か http:// の URL を取り出す。
func ExtractAuthURL(text string) string {
	clean := StripANSI(text)
	for _, scheme := range []string{"https://", "http://"} {
		off := 0
		for {
			rel := strings.Index(clean[off:], scheme)
			if rel < 0 {
				break
			}
			start := off + rel
			rest := clean[start:]
			end := strings.IndexFunc(rest, func(r rune) bool { return isSpace(r) || strings.ContainsRune("\"'<>", r) })
			if end < 0 {
				end = len(rest)
			}
			cand := strings.TrimRight(rest[:end], ".,;)]")
			after := cand[len(scheme):]
			if after != "" && !strings.HasPrefix(after, "/") {
				return cand
			}
			off = start + len(scheme)
		}
	}
	return ""
}

var userCodeLabels = []string{"enter code:", "enter the code:", "user code:", "one-time code:", "verification code:", "device code:", "user_code:"}

// ExtractUserCode は出力か URL のクエリからデバイスコードを取り出す。
func ExtractUserCode(text string) string {
	clean := StripANSI(text)
	lower := asciiLower(clean)
	for _, label := range userCodeLabels {
		pos := strings.Index(lower, label)
		if pos < 0 {
			continue
		}
		f := strings.Fields(strings.TrimLeft(clean[pos+len(label):], " \t"))
		if len(f) == 0 {
			continue
		}
		code := strings.Trim(f[0], ".,;)]([\"'")
		if plausibleDeviceCode(code) {
			return code
		}
	}
	for _, marker := range []string{"?user_code=", "&user_code="} {
		pos := strings.Index(clean, marker)
		if pos < 0 {
			continue
		}
		after := clean[pos+len(marker):]
		end := strings.IndexFunc(after, func(r rune) bool { return r == '&' || r == '#' || isSpace(r) })
		if end < 0 {
			end = len(after)
		}
		if code := after[:end]; plausibleDeviceCode(code) {
			return code
		}
	}
	return ""
}

func plausibleDeviceCode(code string) bool {
	if len(code) < 4 || len(code) > 32 {
		return false
	}
	switch asciiLower(code) {
	case "true", "false", "null", "none":
		return false
	}
	strong := false
	for i := range len(code) {
		c := code[i]
		switch {
		case c >= 'A' && c <= 'Z', c >= '0' && c <= '9':
			strong = true
		case c >= 'a' && c <= 'z', c == '-', c == '_':
		default:
			return false
		}
	}
	return strong
}

// asciiLower は ASCII だけを小文字にする（バイト位置を変えない）。
func asciiLower(s string) string {
	b := []byte(s)
	for i, c := range b {
		if c >= 'A' && c <= 'Z' {
			b[i] = c + 'a' - 'A'
		}
	}
	return string(b)
}

// ExtractExpiresIn は出力から有効期限（秒）を取り出す。見つからなければ ok=false。
func ExtractExpiresIn(text string) (secs uint64, ok bool) {
	lower := asciiLower(StripANSI(text))
	for _, marker := range []string{"expires_in:", "expires_in=", "expiresin:", "expires in "} {
		pos := strings.Index(lower, marker)
		if pos < 0 {
			continue
		}
		after := strings.TrimLeft(lower[pos+len(marker):], " \t\r\n")
		d := 0
		for d < len(after) && after[d] >= '0' && after[d] <= '9' {
			d++
		}
		if d == 0 {
			continue
		}
		n, err := strconv.ParseUint(after[:d], 10, 64)
		if err != nil {
			continue
		}
		unit := ""
		if f := strings.Fields(after[d:]); len(f) > 0 {
			unit = strings.TrimRightFunc(f[0], func(r rune) bool { return !(r >= 'a' && r <= 'z') })
		}
		switch unit {
		case "m", "min", "mins", "minute", "minutes":
			return satMul(n, 60), true
		case "h", "hr", "hrs", "hour", "hours":
			return satMul(n, 3600), true
		}
		return n, true
	}
	return 0, false
}

func satMul(a, b uint64) uint64 {
	if a != 0 && a > ^uint64(0)/b {
		return ^uint64(0)
	}
	return a * b
}

// LooksExpired は出力が URL・トークンの期限切れを表しているか。
func LooksExpired(text string) bool {
	clean := StripANSI(text)
	return strings.Contains(asciiLower(clean), "expired") || strings.Contains(clean, "期限切れ") || strings.Contains(clean, "期限が切れ")
}

// ReadJSONObject は JSON オブジェクトのファイルを読む。無い・空なら空のマップ。
func ReadJSONObject(path string) (map[string]jsontext.Value, error) {
	raw, err := os.ReadFile(path)
	if errors.Is(err, fs.ErrNotExist) {
		return map[string]jsontext.Value{}, nil
	}
	if err != nil {
		return nil, &Error{Kind: KindIO, Err: err}
	}
	raw = bytes.TrimSpace(bytes.TrimPrefix(raw, []byte("\uFEFF")))
	if len(raw) == 0 {
		return map[string]jsontext.Value{}, nil
	}
	if raw[0] != '{' {
		return nil, Errorf(KindProtocol, "既存の認証ファイル（%s）が JSON オブジェクトではありません", path)
	}
	m := map[string]jsontext.Value{}
	if err := json.Unmarshal(raw, &m); err != nil {
		return nil, Errorf(KindProtocol, "既存の認証ファイル（%s）の JSON 解析に失敗しました", path)
	}
	return m, nil
}

// WriteJSONFile0600 は親を（作るなら 0700 で）作り、0600 の一時ファイルを経て JSON を置き換える。
func WriteJSONFile0600(path string, v any) error {
	dir := filepath.Dir(path)
	if _, err := os.Stat(dir); errors.Is(err, fs.ErrNotExist) {
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return &Error{Kind: KindIO, Err: err}
		}
	}
	body, err := json.Marshal(v, jsontext.WithIndent("  "))
	if err != nil {
		return Errorf(KindProtocol, "認証ファイルを書き出せません")
	}
	body = append(body, '\n')
	var rnd [8]byte
	_, _ = rand.Read(rnd[:])
	tmp := filepath.Join(dir, "."+filepath.Base(path)+".tmp."+hex.EncodeToString(rnd[:]))
	f, err := os.OpenFile(tmp, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return &Error{Kind: KindIO, Err: err}
	}
	_, err = f.Write(body)
	if err == nil {
		err = f.Sync()
	}
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err == nil {
		err = os.Rename(tmp, path)
	}
	if err != nil {
		os.Remove(tmp)
		return &Error{Kind: KindIO, Err: err}
	}
	return nil
}
