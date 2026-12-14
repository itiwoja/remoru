package attach

import (
	"encoding/base64"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/itiwoja/remoru/internal/protocol"
)

var pngBytes = []byte("\x89PNG\r\n\x1a\nrest")

func img(mime string, b []byte) protocol.ChatImage {
	return protocol.ChatImage{MimeType: mime, Data: base64.StdEncoding.EncodeToString(b)}
}

func TestSaveWritesFiles(t *testing.T) {
	d := Dir{Root: t.TempDir()}
	paths, err := d.Save("S1", []protocol.ChatImage{img("image/png", pngBytes), img("image/jpeg", []byte{0xff, 0xd8, 0xff, 1})})
	if err != nil {
		t.Fatal(err)
	}
	if len(paths) != 2 || filepath.Ext(paths[0]) != ".png" || filepath.Ext(paths[1]) != ".jpg" {
		t.Fatalf("paths = %v", paths)
	}
	for _, p := range paths {
		if !filepath.IsAbs(p) || filepath.Dir(p) != filepath.Join(d.Root, "S1") {
			t.Fatalf("置き場所が違います: %s", p)
		}
		fi, err := os.Stat(p)
		if err != nil || fi.Mode().Perm() != 0o600 {
			t.Fatalf("stat %s: %v %v", p, fi, err)
		}
	}
	got, _ := os.ReadFile(paths[0])
	if string(got) != string(pngBytes) {
		t.Fatal("中身が違います")
	}
	if err := d.RemoveSession("S1"); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(d.Root, "S1")); !os.IsNotExist(err) {
		t.Fatal("消えていません")
	}
}

func TestSaveRejects(t *testing.T) {
	d := Dir{Root: t.TempDir()}
	cases := map[string][]protocol.ChatImage{
		"形式":     {img("image/svg+xml", []byte("<svg/>"))},
		"中身":     {img("image/png", []byte("not png"))},
		"base64": {{MimeType: "image/png", Data: "!!"}},
		"枚数":     {img("image/png", pngBytes), img("image/png", pngBytes), img("image/png", pngBytes), img("image/png", pngBytes), img("image/png", pngBytes)},
		"大きさ":    {img("image/png", append(append([]byte{}, pngBytes...), make([]byte, MaxTotalBytes)...))},
	}
	for name, in := range cases {
		if _, err := d.Save("S1", in); !errors.Is(err, ErrInvalid) {
			t.Errorf("%s: err = %v", name, err)
		}
	}
	if _, err := os.Stat(filepath.Join(d.Root, "S1")); !os.IsNotExist(err) {
		t.Fatal("不正なときは何も書きません")
	}
}

func TestPrompt(t *testing.T) {
	if got := Prompt("hi", nil); got != "hi" {
		t.Fatal(got)
	}
	got := Prompt("見て", []string{"/a/1.png", "/a/2.png"})
	want := "見て\n\n[Attached image: /a/1.png]\n[Attached image: /a/2.png]"
	if got != want {
		t.Fatalf("got %q", got)
	}
	if got := Prompt("", []string{"/a/1.png"}); !strings.HasPrefix(got, LinePrefix) {
		t.Fatal(got)
	}
}
