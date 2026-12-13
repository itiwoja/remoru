package pi

import (
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"net/url"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"sync"

	"github.com/itiwoja/remoru/host/internal/harness"
	"github.com/itiwoja/remoru/internal/protocol"
)

// プロバイダの登録（docs/design/01_requirements.md「AI のプロバイダ」）。
//
// 組み込みのプロバイダの API キーは Pi の auth.json（`{"<id>": {"type": "api_key", "key": "..."}}`）に、
// カスタムのプロバイダは models.json の `providers.<id>`（name・baseUrl・api・apiKey・models[]）に書く。
// どちらも 0600 で原子的に書き換え、触らない項目はそのまま残す。キーはクライアントへ返さない。

// builtinProvider は API キーで使える Pi の組み込みプロバイダ。
type builtinProvider struct {
	id   string
	name string
	// Pi が読む環境変数（どれかが入っていれば env）
	env []string
}

// builtinProviders は画面に出す順。Pi の env-api-keys の対応表から、API キー 1 つで使えるものを選んだ。
var builtinProviders = []builtinProvider{
	{"anthropic", "Anthropic", []string{"ANTHROPIC_API_KEY", "ANTHROPIC_OAUTH_TOKEN", "ANTHROPIC_AUTH_TOKEN"}},
	{"openai", "OpenAI", []string{"OPENAI_API_KEY"}},
	{"google", "Google Gemini", []string{"GEMINI_API_KEY"}},
	{"openrouter", "OpenRouter", []string{"OPENROUTER_API_KEY"}},
	{"opencode", "OpenCode Zen", []string{"OPENCODE_API_KEY"}},
	{"opencode-go", "OpenCode Go", []string{"OPENCODE_API_KEY"}},
	{"deepseek", "DeepSeek", []string{"DEEPSEEK_API_KEY"}},
	{"mistral", "Mistral", []string{"MISTRAL_API_KEY"}},
	{"xai", "xAI", []string{"XAI_API_KEY"}},
	{"groq", "Groq", []string{"GROQ_API_KEY"}},
	{"cerebras", "Cerebras", []string{"CEREBRAS_API_KEY"}},
	{"vercel-ai-gateway", "Vercel AI Gateway", []string{"AI_GATEWAY_API_KEY"}},
	{"zai", "ZAI Coding Plan", []string{"ZAI_API_KEY"}},
	{"moonshotai", "Moonshot AI", []string{"MOONSHOT_API_KEY"}},
	{"kimi-coding", "Kimi For Coding", []string{"KIMI_API_KEY"}},
	{"minimax", "MiniMax", []string{"MINIMAX_API_KEY"}},
	{"fireworks", "Fireworks", []string{"FIREWORKS_API_KEY"}},
	{"together", "Together AI", []string{"TOGETHER_API_KEY"}},
	{"huggingface", "Hugging Face", []string{"HF_TOKEN"}},
	{"nvidia", "NVIDIA NIM", []string{"NVIDIA_API_KEY"}},
}

// customAPIs はカスタムのプロバイダで選べる API の形式（Pi の models.json の `api`）。
var customAPIs = []string{"openai-completions", "openai-responses", "anthropic-messages", "google-generative-ai"}

var providerIDPattern = regexp.MustCompile(`^[a-z0-9][a-z0-9._-]{0,63}$`)

const (
	maxKeyLen       = 4096
	maxNameLen      = 100
	maxURLLen       = 2048
	maxModelIDLen   = 200
	maxCustomModels = 200
)

// configMu は Pi の設定ファイルの読み書きを 1 つずつにする（同じ Pi を複数の要求が同時に使う）。
var configMu sync.Mutex

func findBuiltin(id string) (builtinProvider, bool) {
	for _, b := range builtinProviders {
		if b.id == id {
			return b, true
		}
	}
	return builtinProvider{}, false
}

func (p *Pi) configPaths() (auth, models string, err error) {
	dir := p.agentDir()
	if dir == "" {
		return "", "", harness.Errorf(harness.KindConfig, "Pi の設定ディレクトリが分かりません")
	}
	return filepath.Join(dir, "auth.json"), filepath.Join(dir, "models.json"), nil
}

// readConfig は auth.json と models.json の providers を読む。
func (p *Pi) readConfig() (authPath, modelsPath string, auth, models, providers object, err error) {
	authPath, modelsPath, err = p.configPaths()
	if err != nil {
		return
	}
	if auth, err = readObjectFile(authPath); err != nil {
		err = &harness.Error{Kind: harness.KindConfig, Err: err}
		return
	}
	if models, err = readObjectFile(modelsPath); err != nil {
		err = &harness.Error{Kind: harness.KindConfig, Err: err}
		return
	}
	if v, ok := models.get("providers"); ok {
		if providers, err = parseObject(v); err != nil {
			err = harness.Errorf(harness.KindConfig, "models.json の providers を読めません")
			return
		}
	}
	return
}

func authStatus(auth object, id string) protocol.AiKeyStatus {
	entry, ok := auth.getObject(id)
	if !ok {
		return protocol.AiKeyStatusNone
	}
	switch entry.getString("type") {
	case "api_key":
		return protocol.AiKeyStatusAPIKey
	case "oauth":
		return protocol.AiKeyStatusOAuth
	}
	return protocol.AiKeyStatusNone
}

// Providers は組み込みのプロバイダ（auth.json にだけあるものを含む）とカスタムのプロバイダを返す。
// アカウントでログインできるもの（取れなければ無し）には LoginLabel を付ける。
func (p *Pi) Providers(ctx context.Context) (protocol.AiProvidersResponse, error) {
	// 一覧を取れなくても API キーの登録はできるので、エラーは無視する
	logins, _ := p.loginProviders(ctx)
	loginOf := func(id string) (loginProvider, bool) {
		for _, lp := range logins {
			if lp.ID == id {
				return lp, true
			}
		}
		return loginProvider{}, false
	}
	labelOf := func(id string) *string {
		if lp, ok := loginOf(id); ok {
			return &lp.Label
		}
		return nil
	}
	configMu.Lock()
	defer configMu.Unlock()
	_, _, auth, _, providers, err := p.readConfig()
	if err != nil {
		return protocol.AiProvidersResponse{}, err
	}
	out := make([]protocol.AiProvider, 0, len(builtinProviders)+len(logins)+len(auth)+len(providers))
	shown := map[string]bool{}
	for _, b := range builtinProviders {
		shown[b.id] = true
		st := authStatus(auth, b.id)
		if st == protocol.AiKeyStatusNone {
			for _, name := range b.env {
				if os.Getenv(name) != "" {
					st = protocol.AiKeyStatusEnv
					break
				}
			}
		}
		out = append(out, protocol.AiProvider{ID: b.id, Name: b.name, KeyStatus: st, Models: []string{}, APIKey: true, LoginLabel: labelOf(b.id)})
	}
	// アカウントでログインできるもの（openai-codex など）
	for _, lp := range logins {
		if shown[lp.ID] {
			continue
		}
		if _, ok := providers.getObject(lp.ID); ok {
			continue
		}
		shown[lp.ID] = true
		out = append(out, protocol.AiProvider{ID: lp.ID, Name: lp.Name, KeyStatus: authStatus(auth, lp.ID), Models: []string{}, LoginLabel: labelOf(lp.ID)})
	}
	// どちらにも無いが登録のあるもの（一覧を取れなかったときのログインなど）も消せるように出す
	for _, m := range auth {
		if shown[m.name] {
			continue
		}
		if _, ok := providers.getObject(m.name); ok {
			continue
		}
		out = append(out, protocol.AiProvider{ID: m.name, Name: m.name, KeyStatus: authStatus(auth, m.name), Models: []string{}})
	}
	for _, m := range providers {
		if _, ok := findBuiltin(m.name); ok {
			// 組み込みの上書き（baseUrl だけ変えるなど）はカスタムとして出さない
			continue
		}
		entry, ok := providers.getObject(m.name)
		if !ok {
			continue
		}
		name := entry.getString("name")
		if name == "" {
			name = m.name
		}
		st := authStatus(auth, m.name)
		if entry.getString("apiKey") != "" {
			st = protocol.AiKeyStatusAPIKey
		}
		baseURL, api := entry.getString("baseUrl"), entry.getString("api")
		models := []string{}
		if v, ok := entry.get("models"); ok {
			models = modelIDs(v)
		}
		out = append(out, protocol.AiProvider{
			ID: m.name, Name: name, Custom: true, KeyStatus: st,
			BaseURL: &baseURL, API: &api, Models: models,
		})
	}
	return protocol.AiProvidersResponse{Providers: out, CustomAPIs: append([]string(nil), customAPIs...)}, nil
}

// modelIDs は models.json の models[] から id を取り出す。
func modelIDs(v []byte) []string {
	out := []string{}
	for _, raw := range splitArray(v) {
		o, err := parseObject(raw)
		if err != nil {
			continue
		}
		if id := o.getString("id"); id != "" {
			out = append(out, id)
		}
	}
	return out
}

// SaveProvider は組み込みの API キー（auth.json）かカスタムのプロバイダ（models.json）を登録する。
func (p *Pi) SaveProvider(_ context.Context, req protocol.AiProviderSave) error {
	id := strings.TrimSpace(req.ID)
	if !providerIDPattern.MatchString(id) {
		return harness.Errorf(harness.KindInvalidParam, "プロバイダの ID は英小文字・数字・. _ - で 64 文字までにしてください")
	}
	var key string
	if req.APIKey != nil {
		key = strings.TrimSpace(*req.APIKey)
		if err := validateKey(key); err != nil {
			return err
		}
	}
	configMu.Lock()
	defer configMu.Unlock()
	authPath, modelsPath, auth, models, providers, err := p.readConfig()
	if err != nil {
		return err
	}

	if req.Custom == nil {
		if key == "" {
			return harness.Errorf(harness.KindInvalidParam, "API キーを入れてください")
		}
		if _, ok := providers.getObject(id); ok {
			if _, builtin := findBuiltin(id); !builtin {
				return harness.Errorf(harness.KindInvalidParam, "%s はカスタムのプロバイダです", id)
			}
		}
		entry := object{}
		if err := entry.setAny("type", "api_key"); err != nil {
			return err
		}
		if err := entry.setAny("key", key); err != nil {
			return err
		}
		// 前の登録が API キーなら、Pi が読む env（アカウント ID など）は残す
		if old, ok := auth.getObject(id); ok && old.getString("type") == "api_key" {
			if env, ok := old.get("env"); ok {
				entry.set("env", env)
			}
		}
		b, err := entry.marshal()
		if err != nil {
			return err
		}
		auth.set(id, b)
		if err := writeObjectFile(authPath, auth); err != nil {
			return &harness.Error{Kind: harness.KindConfig, Err: err}
		}
		return nil
	}

	c, err := validateCustom(id, *req.Custom)
	if err != nil {
		return err
	}
	entry, exists := providers.getObject(id)
	if !exists {
		entry = object{}
	}
	if err := entry.setAny("name", c.Name); err != nil {
		return err
	}
	if err := entry.setAny("baseUrl", c.BaseURL); err != nil {
		return err
	}
	if err := entry.setAny("api", c.API); err != nil {
		return err
	}
	if req.APIKey != nil {
		if key == "" {
			entry.remove("apiKey")
		} else if err := entry.setAny("apiKey", key); err != nil {
			return err
		}
	}
	// 前からあるモデルは手で足した項目（contextWindow など）ごと残す
	old := map[string]jsontext.Value{}
	if v, ok := entry.get("models"); ok {
		for _, raw := range splitArray(v) {
			if o, err := parseObject(raw); err == nil {
				if mid := o.getString("id"); mid != "" {
					old[mid] = raw
				}
			}
		}
	}
	list := make([]any, 0, len(c.Models))
	for _, mid := range c.Models {
		if raw, ok := old[mid]; ok {
			list = append(list, raw)
		} else {
			list = append(list, map[string]string{"id": mid})
		}
	}
	if err := entry.setAny("models", list); err != nil {
		return err
	}
	b, err := entry.marshal()
	if err != nil {
		return err
	}
	providers.set(id, b)
	pb, err := providers.marshal()
	if err != nil {
		return err
	}
	models.set("providers", pb)
	if err := writeObjectFile(modelsPath, models); err != nil {
		return &harness.Error{Kind: harness.KindConfig, Err: err}
	}
	return nil
}

// DeleteProvider は組み込みなら auth.json の登録を、カスタムなら models.json の項目（と auth.json の同じ ID）を消す。
func (p *Pi) DeleteProvider(_ context.Context, id string) error {
	configMu.Lock()
	defer configMu.Unlock()
	authPath, modelsPath, auth, models, providers, err := p.readConfig()
	if err != nil {
		return err
	}
	_, builtin := findBuiltin(id)
	removedCustom := false
	if !builtin && providers.remove(id) {
		removedCustom = true
		pb, err := providers.marshal()
		if err != nil {
			return err
		}
		models.set("providers", pb)
		if err := writeObjectFile(modelsPath, models); err != nil {
			return &harness.Error{Kind: harness.KindConfig, Err: err}
		}
	}
	if auth.remove(id) {
		if err := writeObjectFile(authPath, auth); err != nil {
			return &harness.Error{Kind: harness.KindConfig, Err: err}
		}
		return nil
	}
	if !removedCustom {
		return harness.Errorf(harness.KindNotFound, "%s は登録されていません", id)
	}
	return nil
}

func validateKey(key string) error {
	if len(key) > maxKeyLen {
		return harness.Errorf(harness.KindInvalidParam, "API キーが長すぎます")
	}
	if strings.ContainsAny(key, "\r\n\t") {
		return harness.Errorf(harness.KindInvalidParam, "API キーに改行やタブは使えません")
	}
	if strings.HasPrefix(key, "!") {
		// Pi は ! で始まる値をコマンドとして実行する。画面からは文字どおりのキーだけを受け付ける
		return harness.Errorf(harness.KindInvalidParam, "! で始まる値（コマンド）は登録できません。ホストで直接設定してください")
	}
	return nil
}

func validateCustom(id string, c protocol.AiCustomProvider) (protocol.AiCustomProvider, error) {
	if _, ok := findBuiltin(id); ok {
		return c, harness.Errorf(harness.KindInvalidParam, "%s は組み込みのプロバイダと同じ ID です", id)
	}
	c.Name = strings.TrimSpace(c.Name)
	if c.Name == "" {
		c.Name = id
	}
	if len([]rune(c.Name)) > maxNameLen {
		return c, harness.Errorf(harness.KindInvalidParam, "表示名が長すぎます")
	}
	c.BaseURL = strings.TrimSpace(c.BaseURL)
	u, err := url.Parse(c.BaseURL)
	if err != nil || (u.Scheme != "http" && u.Scheme != "https") || u.Host == "" || len(c.BaseURL) > maxURLLen {
		return c, harness.Errorf(harness.KindInvalidParam, "Base URL は http:// か https:// で始まる URL にしてください")
	}
	allowed := false
	for _, a := range customAPIs {
		if c.API == a {
			allowed = true
		}
	}
	if !allowed {
		return c, harness.Errorf(harness.KindInvalidParam, "API の形式が不正です")
	}
	seen := map[string]bool{}
	models := make([]string, 0, len(c.Models))
	for _, m := range c.Models {
		m = strings.TrimSpace(m)
		if m == "" || seen[m] {
			continue
		}
		if len(m) > maxModelIDLen || strings.ContainsAny(m, " \r\n\t") {
			return c, harness.Errorf(harness.KindInvalidParam, "モデル ID が不正です")
		}
		seen[m] = true
		models = append(models, m)
	}
	if len(models) == 0 {
		return c, harness.Errorf(harness.KindInvalidParam, "モデルを 1 つ以上入れてください")
	}
	if len(models) > maxCustomModels {
		return c, harness.Errorf(harness.KindInvalidParam, "モデルが多すぎます")
	}
	c.Models = models
	return c, nil
}

// splitArray は JSON の配列を要素ごとに分ける。配列でなければ空。
func splitArray(v []byte) []jsontext.Value {
	var out []jsontext.Value
	if json.Unmarshal(v, &out) != nil {
		return nil
	}
	return out
}
