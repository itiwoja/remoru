package install

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/itiwoja/remoru/host/internal/store"
)

var ctx = context.Background()

func mode(t *testing.T, p string) os.FileMode {
	t.Helper()
	fi, err := os.Stat(p)
	if err != nil {
		t.Fatal(err)
	}
	return fi.Mode().Perm()
}

func stepOpts(data, repos string) UserStepOptions {
	return UserStepOptions{DataDir: data, ReposRoot: repos, DBPath: filepath.Join(data, "remoru.db")}
}

func loadConfig(t *testing.T, db string) store.HostConfig {
	t.Helper()
	st, err := store.OpenReadOnly(ctx, db)
	if err != nil {
		t.Fatal(err)
	}
	defer st.Close()
	cfg, err := st.LoadHostConfig(ctx)
	if err != nil {
		t.Fatal(err)
	}
	return cfg
}

func TestUserStepCreatesEverythingWithPrivateModes(t *testing.T) {
	tmp := t.TempDir()
	data := filepath.Join(tmp, ".local/share/remoru")
	repos := filepath.Join(tmp, "remoru/repos")
	res, err := RunUserStep(ctx, stepOpts(data, repos))
	if err != nil || res.Token == nil || !res.ConfigSaved {
		t.Fatal(res, err)
	}
	b, _ := os.ReadFile(filepath.Join(data, "token"))
	if strings.TrimSpace(string(b)) != *res.Token {
		t.Fatal("token")
	}
	if mode(t, data) != 0o700 || mode(t, filepath.Join(data, "token")) != 0o600 || mode(t, filepath.Join(data, "remoru.db")) != 0o600 ||
		mode(t, repos) != 0o755 || mode(t, filepath.Join(tmp, ".local/share")) == 0o700 {
		t.Fatal("権限")
	}
	cfg := loadConfig(t, filepath.Join(data, "remoru.db"))
	if cfg.ReposRoot == nil || *cfg.ReposRoot != repos || !cfg.InstallDone {
		t.Fatalf("%+v", cfg)
	}
}

func TestUserStepRerunReusesTokenAndFixesModes(t *testing.T) {
	tmp := t.TempDir()
	data, repos := filepath.Join(tmp, "d"), filepath.Join(tmp, "r")
	first, err := RunUserStep(ctx, stepOpts(data, repos))
	if err != nil {
		t.Fatal(err)
	}
	os.Chmod(data, 0o755)
	os.Chmod(repos, 0o700)
	second, err := RunUserStep(ctx, stepOpts(data, repos))
	if err != nil || *first.Token != *second.Token {
		t.Fatal(second, err)
	}
	if mode(t, data) != 0o700 || mode(t, repos) != 0o755 {
		t.Fatal("権限を直していない")
	}
}

func TestUserStepKeepsRevokedToken(t *testing.T) {
	tmp := t.TempDir()
	data := filepath.Join(tmp, "d")
	os.MkdirAll(data, 0o700)
	os.WriteFile(filepath.Join(data, "token"), nil, 0o600)
	res, err := RunUserStep(ctx, stepOpts(data, filepath.Join(tmp, "r")))
	if err != nil || res.Token != nil {
		t.Fatal(res, err)
	}
	if b, _ := os.ReadFile(filepath.Join(data, "token")); len(b) != 0 {
		t.Fatal("作り直した")
	}
}

func TestUserStepWhileServiceRunning(t *testing.T) {
	tmp := t.TempDir()
	data, repos := filepath.Join(tmp, "d"), filepath.Join(tmp, "r")
	if _, err := RunUserStep(ctx, stepOpts(data, repos)); err != nil {
		t.Fatal(err)
	}
	// serve が DB を開いている
	held, err := store.Open(ctx, filepath.Join(data, "remoru.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer held.Close()

	o := stepOpts(data, repos)
	o.ServiceRunning, o.ReposRootExplicit = true, true
	res, err := RunUserStep(ctx, o)
	if err != nil || res.ConfigSaved || res.Token == nil {
		t.Fatal(res, err)
	}
	// 違う値は、何も作らずに断る
	other := filepath.Join(tmp, "other")
	o = stepOpts(data, other)
	o.ServiceRunning, o.ReposRootExplicit = true, true
	if _, err := RunUserStep(ctx, o); err == nil || !strings.Contains(err.Error(), "systemctl stop remoru") {
		t.Fatal(err)
	}
	if _, err := os.Stat(other); err == nil {
		t.Fatal("作ってしまった")
	}
	// --repos-root を付けなければ確かめず、設定も書かない
	o = stepOpts(data, other)
	o.ServiceRunning = true
	if res, err := RunUserStep(ctx, o); err != nil || res.ConfigSaved {
		t.Fatal(res, err)
	}
	if cfg := loadConfig(t, filepath.Join(data, "remoru.db")); *cfg.ReposRoot != repos {
		t.Fatal(*cfg.ReposRoot)
	}
}

func TestUserStepRunningWithoutRecordRejectsExplicitReposRoot(t *testing.T) {
	tmp := t.TempDir()
	data := filepath.Join(tmp, "d")
	os.MkdirAll(data, 0o700)
	repos := filepath.Join(tmp, "r")
	o := stepOpts(data, repos)
	o.ServiceRunning, o.ReposRootExplicit = true, true
	if _, err := RunUserStep(ctx, o); err == nil || !strings.Contains(err.Error(), "systemctl stop remoru") {
		t.Fatal(err)
	}
	if _, err := os.Stat(repos); err == nil {
		t.Fatal("作ってしまった")
	}
}

func TestUserStepDBErrorsFail(t *testing.T) {
	tmp := t.TempDir()
	data := filepath.Join(tmp, "d")
	os.MkdirAll(filepath.Join(data, "remoru.db"), 0o700) // DB の位置がディレクトリ
	if _, err := RunUserStep(ctx, stepOpts(data, filepath.Join(tmp, "r"))); err == nil {
		t.Fatal("失敗しない")
	}
}

func TestUserStepRejectsLinkedOverlapAndMntBeforeCreating(t *testing.T) {
	tmp := t.TempDir()
	data := filepath.Join(tmp, "data")
	alias := filepath.Join(tmp, "alias")
	os.Symlink(data, alias) // まだ無い data へのリンク
	if _, err := RunUserStep(ctx, stepOpts(data, alias)); err == nil {
		t.Fatal("同一")
	}
	nested := filepath.Join(tmp, "nested")
	os.Symlink(filepath.Join(data, "sub"), nested)
	if _, err := RunUserStep(ctx, stepOpts(data, nested)); err == nil {
		t.Fatal("入れ子")
	}
	repos := filepath.Join(tmp, "repos")
	dataLink := filepath.Join(tmp, "data-link")
	os.Symlink(filepath.Join(repos, "d"), dataLink)
	if _, err := RunUserStep(ctx, stepOpts(dataLink, repos)); err == nil {
		t.Fatal("逆向き")
	}
	for _, p := range []string{data, repos} {
		if _, err := os.Stat(p); err == nil {
			t.Fatalf("%s を作った", p)
		}
	}

	windows := filepath.Join(tmp, "windows")
	os.Symlink("/mnt/c", windows)
	if _, err := RunUserStep(ctx, stepOpts(data, filepath.Join(windows, "repos"))); err == nil || !strings.Contains(err.Error(), "/mnt") {
		t.Fatal(err)
	}
	if _, err := RunUserStep(ctx, stepOpts(filepath.Join(windows, "data"), repos)); err == nil {
		t.Fatal("data が /mnt")
	}
	sneaky := filepath.Join(tmp, "sneaky")
	os.Symlink(strings.Repeat("../", strings.Count(tmp, "/")+2)+"mnt/c", sneaky)
	if _, err := RunUserStep(ctx, stepOpts(data, sneaky)); err == nil {
		t.Fatal("相対リンク")
	}
	if _, err := RunUserStep(ctx, stepOpts(data, filepath.Join(tmp, "bad\xff"))); err == nil {
		t.Fatal("UTF-8 でない")
	}
	for _, p := range []string{data, repos} {
		if _, err := os.Stat(p); err == nil {
			t.Fatalf("%s を作った", p)
		}
	}
}

func TestResolveReal(t *testing.T) {
	tmp := t.TempDir()
	os.Symlink(filepath.Join(tmp, "target"), filepath.Join(tmp, "link"))
	got, err := resolveReal(filepath.Join(tmp, "link", "x", "..", "y"))
	if err != nil || got != filepath.Join(tmp, "target", "y") {
		t.Fatal(got, err)
	}
	os.Symlink("loop", filepath.Join(tmp, "loop"))
	if _, err := resolveReal(filepath.Join(tmp, "loop")); err == nil {
		t.Fatal("ループ")
	}
	if _, err := resolveReal("rel"); err == nil {
		t.Fatal("相対")
	}
}

// ホームに展開した実行ファイル ~/remoru があると、既定の ~/remoru/repos を作れない。直し方を出し、トークンも作らない。
func TestUserStepExplainsFileInTheWay(t *testing.T) {
	tmp := t.TempDir()
	os.WriteFile(filepath.Join(tmp, "remoru"), []byte("binary"), 0o755)
	data := filepath.Join(tmp, ".local/share/remoru")
	_, err := RunUserStep(ctx, stepOpts(data, filepath.Join(tmp, "remoru", "repos")))
	if err == nil || !strings.Contains(err.Error(), filepath.Join(tmp, "remoru")+" がディレクトリではないファイルです") || !strings.Contains(err.Error(), "--repos-root") {
		t.Fatal(err)
	}
	if _, err := os.Stat(data); err == nil {
		t.Fatal("データディレクトリを作ってしまった")
	}
}
