package harness

import (
	"os"
	"path/filepath"
	"testing"
)

func TestExtractURLAndCodeFromRealCLIOutputs(t *testing.T) {
	cases := []struct{ text, url, code string }{
		{"Select OpenAI Codex login method: Device code login (headless)\nOpen https://auth.openai.com/codex/device and enter code: GE2S-FZJQY\nWaiting for authentication...\n",
			"https://auth.openai.com/codex/device", "GE2S-FZJQY"},
		{"Select Anthropic login method: Copy code login (headless)\nOpen this URL to sign in:\n  https://claude.ai/oauth/authorize?code=true&client_id=abc\nPaste the code Anthropic shows after you sign in: (code#state): ",
			"https://claude.ai/oauth/authorize?code=true&client_id=abc", ""},
		{"Opening browser to sign in…\nIf the browser didn't open, visit:\nhttps://claude.ai/oauth/authorize?z-token123\nPaste code here if prompted > ",
			"https://claude.ai/oauth/authorize?z-token123", ""},
		{"https://opencode.ai/console/device?user_code=BLLF-SBBP&client_id=opencode-cli",
			"https://opencode.ai/console/device?user_code=BLLF-SBBP&client_id=opencode-cli", "BLLF-SBBP"},
		{"Enter code: BLLF-SBBP", "", "BLLF-SBBP"},
		{"\x1b[36mhttps://example.com/auth\x1b[0m and enter code: \x1b[1mABCD-1234\x1b[0m\n", "https://example.com/auth", "ABCD-1234"},
		{"see https:/// then (https://example.com/x).", "https://example.com/x", ""},
	}
	for _, c := range cases {
		if got := ExtractAuthURL(c.text); got != c.url {
			t.Errorf("url %q: got %q want %q", c.text, got, c.url)
		}
		if got := ExtractUserCode(c.text); got != c.code {
			t.Errorf("code %q: got %q want %q", c.text, got, c.code)
		}
	}
}

func TestExtractExpiresIn(t *testing.T) {
	cases := []struct {
		text string
		secs uint64
		ok   bool
	}{
		{"Link expires in 15 minutes.", 900, true},
		{"expires in 300 seconds", 300, true},
		{"expires in 2 hours", 7200, true},
		{"expires_in: 0", 0, true},
		{"no expiry info", 0, false},
	}
	for _, c := range cases {
		if s, ok := ExtractExpiresIn(c.text); s != c.secs || ok != c.ok {
			t.Errorf("%q: got %d %v", c.text, s, ok)
		}
	}
}

func TestValidateTokenAndProvider(t *testing.T) {
	for _, bad := range []string{"", "   ", "line1\nline2", "a\x00b"} {
		if _, err := ValidateToken(bad); err == nil {
			t.Errorf("token %q should be rejected", bad)
		}
	}
	if v, _ := ValidateToken("  tok-val  "); v != "tok-val" {
		t.Fatal(v)
	}
	for _, bad := range []string{"", "--flag", "../etc", "a/b", `a\b`, "a b", "a\tb"} {
		if _, err := ValidateProvider(bad); err == nil {
			t.Errorf("provider %q should be rejected", bad)
		}
	}
	if v, _ := ValidateProvider("opencode-go"); v != "opencode-go" {
		t.Fatal(v)
	}
}

func TestLooksLikeOAuthCode(t *testing.T) {
	for _, s := range []string{"abc123#state456", "https://platform.claude.com/oauth/code/callback?code=abc&state=xyz",
		"http://localhost:53692/callback?code=abc&state=xyz", "code=abc&state=xyz"} {
		if !LooksLikeOAuthCode(s) {
			t.Errorf("%q should look like a code", s)
		}
	}
	for _, s := range []string{"", "sk-ant-api03-abcdef123456", "sk-proj-abcdef123456", "tok-codex-12345", "#only-state",
		"only-code#", "a#b#c", "code#state with space", "https://example.com/no-code"} {
		if LooksLikeOAuthCode(s) {
			t.Errorf("%q should not look like a code", s)
		}
	}
}

func TestLooksExpired(t *testing.T) {
	if !LooksExpired("Error: device code EXPIRED") || !LooksExpired("期限切れです") || LooksExpired("ok") {
		t.Fatal()
	}
}

func TestErrorCodesAndSafeMessages(t *testing.T) {
	e := &Error{Kind: KindCommandFailed, Msg: "secret-output sk-123"}
	if e.Code() != "HARNESS_UNAVAILABLE" || e.SafeMessage() != "ハーネスの認証コマンドが失敗しました" {
		t.Fatal(e.Code(), e.SafeMessage())
	}
	if (&Error{Kind: KindNotSignedIn}).Code() != "HARNESS_NOT_SIGNED_IN" || (&Error{Kind: KindSigninExpired}).Code() != "INVALID_PARAM" {
		t.Fatal()
	}
	if (&Error{Kind: KindCLINotFound, Msg: "pi"}).Error() != "ハーネスの CLI（pi）が見つかりません" {
		t.Fatal()
	}
}

func TestJSONFileKeepsOtherKeysAndIsPrivate(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "agent")
	path := filepath.Join(dir, "auth.json")
	m, err := ReadJSONObject(path)
	if err != nil || len(m) != 0 {
		t.Fatal(m, err)
	}
	if err := os.MkdirAll(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte("\xef\xbb\xbf{\"other\":{\"type\":\"oauth\"}}"), 0o644); err != nil {
		t.Fatal(err)
	}
	m, err = ReadJSONObject(path)
	if err != nil || string(m["other"]) != `{"type":"oauth"}` {
		t.Fatal(m, err)
	}
	m["new"] = []byte(`{"k":1}`)
	if err := WriteJSONFile0600(path, m); err != nil {
		t.Fatal(err)
	}
	fi, _ := os.Stat(path)
	if fi.Mode().Perm() != 0o600 {
		t.Fatal(fi.Mode())
	}
	m, _ = ReadJSONObject(path)
	if len(m) != 2 {
		t.Fatal(m)
	}
	if err := os.WriteFile(path, []byte("[1]"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := ReadJSONObject(path); err == nil {
		t.Fatal("array must be rejected")
	}
	// 親が無ければ 0700 で作る
	p2 := filepath.Join(t.TempDir(), "x", "y", "auth.json")
	if err := WriteJSONFile0600(p2, map[string]int{"a": 1}); err != nil {
		t.Fatal(err)
	}
	if fi, _ := os.Stat(filepath.Dir(p2)); fi.Mode().Perm() != 0o700 {
		t.Fatal(fi.Mode())
	}
}
