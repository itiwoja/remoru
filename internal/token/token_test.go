package token

import (
	"errors"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestGenerateIs256BitBase64URL(t *testing.T) {
	a, err := Generate()
	if err != nil {
		t.Fatal(err)
	}
	b, _ := Generate()
	if len(a.Raw()) != 43 || strings.ContainsAny(a.Raw(), "+/=") || a == b {
		t.Fatalf("bad tokens %q %q", a.Raw(), b.Raw())
	}
	if strings.Contains(a.String(), a.Raw()) {
		t.Fatal("String must not reveal the token")
	}
}

func TestVerify(t *testing.T) {
	tok := Token("abc")
	if !tok.Verify("abc") || tok.Verify("abd") || tok.Verify("") || Token("").Verify("") {
		t.Fatal("verify mismatch")
	}
}

func TestLoadOrCreateMakesDirAndFileWithPermissions(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "data")
	a, err := LoadOrCreate(dir)
	if err != nil {
		t.Fatal(err)
	}
	b, err := LoadOrCreate(dir)
	if err != nil || a != b {
		t.Fatalf("second load = %v, %v", b, err)
	}
	if fi, _ := os.Stat(dir); fi.Mode().Perm() != 0o700 {
		t.Errorf("dir perm = %v", fi.Mode().Perm())
	}
	if fi, _ := os.Stat(Path(dir)); fi.Mode().Perm() != 0o600 {
		t.Errorf("file perm = %v", fi.Mode().Perm())
	}
	ents, _ := os.ReadDir(dir)
	if len(ents) != 1 {
		t.Errorf("temp files left: %v", ents)
	}
}

func TestPermissionsAreTightened(t *testing.T) {
	dir := t.TempDir()
	os.Chmod(dir, 0o755)
	os.WriteFile(Path(dir), []byte("tok\n"), 0o644)
	tok, err := Load(dir)
	if err != nil || tok.Raw() != "tok" {
		t.Fatalf("load = %q, %v", tok.Raw(), err)
	}
	if fi, _ := os.Stat(dir); fi.Mode().Perm() != 0o700 {
		t.Errorf("dir perm = %v", fi.Mode().Perm())
	}
	if fi, _ := os.Stat(Path(dir)); fi.Mode().Perm() != 0o600 {
		t.Errorf("file perm = %v", fi.Mode().Perm())
	}
}

func TestLoadMissing(t *testing.T) {
	if _, err := Load(t.TempDir()); !errors.Is(err, fs.ErrNotExist) {
		t.Fatalf("err = %v", err)
	}
}

func TestRevokeAndReissue(t *testing.T) {
	dir := t.TempDir()
	old, _ := LoadOrCreate(dir)
	src := FileSource{DataDir: dir}
	if !src.Verify(old.Raw()) {
		t.Fatal("should accept the current token")
	}
	if err := Revoke(dir); err != nil {
		t.Fatal(err)
	}
	if src.Verify(old.Raw()) || src.Verify("") {
		t.Fatal("revoked token must reject everything")
	}
	if _, err := LoadOrCreate(dir); !errors.Is(err, ErrRevoked) {
		t.Fatalf("LoadOrCreate after revoke = %v", err)
	}
	nt, _ := Generate()
	if err := Replace(dir, nt); err != nil {
		t.Fatal(err)
	}
	if !src.Verify(nt.Raw()) || src.Verify(old.Raw()) {
		t.Fatal("reissue must switch tokens")
	}
	if fi, _ := os.Stat(Path(dir)); fi.Mode().Perm() != 0o600 {
		t.Errorf("file perm = %v", fi.Mode().Perm())
	}
}

func TestRejectsSymlinkedToken(t *testing.T) {
	dir := t.TempDir()
	target := filepath.Join(t.TempDir(), "elsewhere")
	os.WriteFile(target, []byte("tok"), 0o600)
	os.Symlink(target, Path(dir))
	if _, err := Load(dir); !errors.Is(err, ErrUnsafe) {
		t.Fatalf("symlinked token: %v", err)
	}
	if err := Replace(dir, "x"); !errors.Is(err, ErrUnsafe) {
		t.Fatalf("replace over symlink: %v", err)
	}
}

func TestRejectsDataDirThatIsAFile(t *testing.T) {
	f := filepath.Join(t.TempDir(), "file")
	os.WriteFile(f, nil, 0o600)
	if _, err := LoadOrCreate(f); err == nil {
		t.Fatal("expected error")
	}
}
