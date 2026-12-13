package pi

import (
	"context"
	"encoding/json/v2"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

func providersPi(t *testing.T) (*Pi, string) {
	t.Helper()
	for _, b := range builtinProviders {
		for _, e := range b.env {
			t.Setenv(e, "")
		}
	}
	dir := t.TempDir()
	return &Pi{AgentDir: dir}, dir
}

func strp(s string) *string { return &s }

func readJSON(t *testing.T, path string) map[string]any {
	t.Helper()
	b, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	var v map[string]any
	if err := json.Unmarshal(b, &v); err != nil {
		t.Fatal(err)
	}
	return v
}

func findProvider(list []protocol.AiProvider, id string) *protocol.AiProvider {
	for i := range list {
		if list[i].ID == id {
			return &list[i]
		}
	}
	return nil
}

func TestProvidersBuiltinKey(t *testing.T) {
	p, dir := providersPi(t)
	ctx := context.Background()
	authPath := filepath.Join(dir, "auth.json")
	// 既存の登録（OAuth・ほかのキー）は残す
	if err := os.WriteFile(authPath, []byte(`{"openai-codex":{"type":"oauth","access":"a","refresh":"r","expires":1},"google":{"type":"api_key","key":"g","env":{"X":"1"}}}`), 0o644); err != nil {
		t.Fatal(err)
	}

	res, err := p.Providers(ctx)
	if err != nil {
		t.Fatal(err)
	}
	if a := findProvider(res.Providers, "anthropic"); a == nil || a.KeyStatus != protocol.AiKeyStatusNone || a.Custom {
		t.Fatal(a)
	}
	if g := findProvider(res.Providers, "google"); g == nil || g.KeyStatus != protocol.AiKeyStatusAPIKey {
		t.Fatal(g)
	}
	// 一覧に無い組み込みも出す
	if c := findProvider(res.Providers, "openai-codex"); c == nil || c.KeyStatus != protocol.AiKeyStatusOAuth {
		t.Fatal(c)
	}

	if err := p.SaveProvider(ctx, protocol.AiProviderSave{ID: "anthropic", APIKey: strp("  sk-ant-1  ")}); err != nil {
		t.Fatal(err)
	}
	if err := p.SaveProvider(ctx, protocol.AiProviderSave{ID: "google", APIKey: strp("g2")}); err != nil {
		t.Fatal(err)
	}
	fi, err := os.Stat(authPath)
	if err != nil {
		t.Fatal(err)
	}
	if fi.Mode().Perm() != 0o600 {
		t.Fatalf("perm %v", fi.Mode().Perm())
	}
	got := readJSON(t, authPath)
	if a := got["anthropic"].(map[string]any); a["type"] != "api_key" || a["key"] != "sk-ant-1" {
		t.Fatal(a)
	}
	if g := got["google"].(map[string]any); g["key"] != "g2" || g["env"].(map[string]any)["X"] != "1" {
		t.Fatal(g)
	}
	if c := got["openai-codex"].(map[string]any); c["refresh"] != "r" {
		t.Fatal(c)
	}
	// 並び順は前のまま（足したものは末尾）
	b, _ := os.ReadFile(authPath)
	if i, j, k := strings.Index(string(b), "openai-codex"), strings.Index(string(b), `"google"`), strings.Index(string(b), "anthropic"); !(i < j && j < k) {
		t.Fatal(string(b))
	}

	if err := p.DeleteProvider(ctx, "anthropic"); err != nil {
		t.Fatal(err)
	}
	if _, ok := readJSON(t, authPath)["anthropic"]; ok {
		t.Fatal("not deleted")
	}
	var he *harness.Error
	if err := p.DeleteProvider(ctx, "anthropic"); !errors.As(err, &he) || he.Kind != harness.KindNotFound {
		t.Fatal(err)
	}
}

func TestProvidersEnvStatus(t *testing.T) {
	p, _ := providersPi(t)
	t.Setenv("OPENAI_API_KEY", "x")
	res, err := p.Providers(context.Background())
	if err != nil {
		t.Fatal(err)
	}
	if o := findProvider(res.Providers, "openai"); o == nil || o.KeyStatus != protocol.AiKeyStatusEnv {
		t.Fatal(o)
	}
}

func TestProvidersInvalid(t *testing.T) {
	p, dir := providersPi(t)
	ctx := context.Background()
	cases := []protocol.AiProviderSave{
		{ID: "anthropic"},
		{ID: "anthropic", APIKey: strp("")},
		{ID: "anthropic", APIKey: strp("!cat /etc/passwd")},
		{ID: "anthropic", APIKey: strp("a\nb")},
		{ID: "Bad ID", APIKey: strp("k")},
		{ID: "openai", Custom: &protocol.AiCustomProvider{BaseURL: "https://x", API: "openai-completions", Models: []string{"m"}}},
		{ID: "local", Custom: &protocol.AiCustomProvider{BaseURL: "ftp://x", API: "openai-completions", Models: []string{"m"}}},
		{ID: "local", Custom: &protocol.AiCustomProvider{BaseURL: "http://x", API: "bogus", Models: []string{"m"}}},
		{ID: "local", Custom: &protocol.AiCustomProvider{BaseURL: "http://x", API: "openai-completions", Models: []string{" "}}},
	}
	for i, c := range cases {
		var he *harness.Error
		if err := p.SaveProvider(ctx, c); !errors.As(err, &he) || he.Kind != harness.KindInvalidParam {
			t.Fatalf("%d: %v", i, err)
		}
	}
	if _, err := os.Stat(filepath.Join(dir, "auth.json")); !errors.Is(err, os.ErrNotExist) {
		t.Fatal("written")
	}
}

func TestProvidersCustom(t *testing.T) {
	p, dir := providersPi(t)
	ctx := context.Background()
	modelsPath := filepath.Join(dir, "models.json")
	// 組み込みの上書きと、手で足した項目は残す
	if err := os.WriteFile(modelsPath, []byte(`{"$schema":"s","providers":{"openrouter":{"baseUrl":"https://us.openrouter.ai/api/v1"},"local":{"baseUrl":"http://old","api":"openai-completions","headers":{"H":"v"},"models":[{"id":"keep","contextWindow":9}]}}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	err := p.SaveProvider(ctx, protocol.AiProviderSave{ID: "local", APIKey: strp("ollama"), Custom: &protocol.AiCustomProvider{
		Name: "Ollama", BaseURL: "http://localhost:11434/v1", API: "openai-completions", Models: []string{"keep", "qwen", "qwen"},
	}})
	if err != nil {
		t.Fatal(err)
	}
	got := readJSON(t, modelsPath)
	if got["$schema"] != "s" {
		t.Fatal(got)
	}
	provs := got["providers"].(map[string]any)
	if _, ok := provs["openrouter"]; !ok {
		t.Fatal(provs)
	}
	local := provs["local"].(map[string]any)
	if local["name"] != "Ollama" || local["baseUrl"] != "http://localhost:11434/v1" || local["apiKey"] != "ollama" || local["headers"].(map[string]any)["H"] != "v" {
		t.Fatal(local)
	}
	ms := local["models"].([]any)
	if len(ms) != 2 || ms[0].(map[string]any)["contextWindow"] != float64(9) || ms[1].(map[string]any)["id"] != "qwen" {
		t.Fatal(ms)
	}

	res, err := p.Providers(ctx)
	if err != nil {
		t.Fatal(err)
	}
	l := findProvider(res.Providers, "local")
	if l == nil || !l.Custom || l.Name != "Ollama" || l.KeyStatus != protocol.AiKeyStatusAPIKey || *l.API != "openai-completions" || len(l.Models) != 2 {
		t.Fatal(l)
	}
	if o := findProvider(res.Providers, "openrouter"); o == nil || o.Custom {
		t.Fatal(o)
	}

	// キーを null で送ると残す。空で送ると消す
	if err := p.SaveProvider(ctx, protocol.AiProviderSave{ID: "local", Custom: &protocol.AiCustomProvider{BaseURL: "http://x", API: "anthropic-messages", Models: []string{"m"}}}); err != nil {
		t.Fatal(err)
	}
	if l := readJSON(t, modelsPath)["providers"].(map[string]any)["local"].(map[string]any); l["apiKey"] != "ollama" || l["name"] != "local" {
		t.Fatal(l)
	}
	if err := p.SaveProvider(ctx, protocol.AiProviderSave{ID: "local", APIKey: strp(""), Custom: &protocol.AiCustomProvider{BaseURL: "http://x", API: "anthropic-messages", Models: []string{"m"}}}); err != nil {
		t.Fatal(err)
	}
	if l := readJSON(t, modelsPath)["providers"].(map[string]any)["local"].(map[string]any); l["apiKey"] != nil {
		t.Fatal(l)
	}

	if err := p.DeleteProvider(ctx, "local"); err != nil {
		t.Fatal(err)
	}
	provs = readJSON(t, modelsPath)["providers"].(map[string]any)
	if _, ok := provs["local"]; ok {
		t.Fatal(provs)
	}
	// 組み込みの上書きは消さない
	var he *harness.Error
	if err := p.DeleteProvider(ctx, "openrouter"); !errors.As(err, &he) || he.Kind != harness.KindNotFound {
		t.Fatal(err)
	}
	if _, ok := readJSON(t, modelsPath)["providers"].(map[string]any)["openrouter"]; !ok {
		t.Fatal("override removed")
	}
}

func TestProvidersBrokenFile(t *testing.T) {
	p, dir := providersPi(t)
	if err := os.WriteFile(filepath.Join(dir, "auth.json"), []byte(`{"secret-value`), 0o600); err != nil {
		t.Fatal(err)
	}
	_, err := p.Providers(context.Background())
	var he *harness.Error
	if !errors.As(err, &he) || he.Kind != harness.KindConfig || strings.Contains(he.SafeMessage(), "secret") {
		t.Fatal(err)
	}
	// 壊れたファイルは上書きしない
	if err := p.SaveProvider(context.Background(), protocol.AiProviderSave{ID: "anthropic", APIKey: strp("k")}); err == nil {
		t.Fatal("overwrote")
	}
}
