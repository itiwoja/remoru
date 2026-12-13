package pi

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
)

// object は並び順を保つ JSON のオブジェクト。Pi の設定ファイルを書き換えるとき、
// 触らない項目（ユーザーが手で足したものなど）をそのままの順と中身で残すために使う。
type object []member

type member struct {
	name  string
	value jsontext.Value
}

func (o object) get(name string) (jsontext.Value, bool) {
	for _, m := range o {
		if m.name == name {
			return m.value, true
		}
	}
	return nil, false
}

// set は name の値を置き換える。無ければ末尾に足す。
func (o *object) set(name string, v jsontext.Value) {
	for i := range *o {
		if (*o)[i].name == name {
			(*o)[i].value = v
			return
		}
	}
	*o = append(*o, member{name, v})
}

// setAny は v を JSON にして set する。
func (o *object) setAny(name string, v any) error {
	b, err := json.Marshal(v)
	if err != nil {
		return err
	}
	o.set(name, jsontext.Value(b))
	return nil
}

// remove は name を消す。消したら true。
func (o *object) remove(name string) bool {
	for i := range *o {
		if (*o)[i].name == name {
			*o = append((*o)[:i], (*o)[i+1:]...)
			return true
		}
	}
	return false
}

// getString は name の値が文字列ならそれを返す。
func (o object) getString(name string) string {
	v, ok := o.get(name)
	if !ok {
		return ""
	}
	var s string
	if json.Unmarshal(v, &s) != nil {
		return ""
	}
	return s
}

// getObject は name の値がオブジェクトならそれを返す。
func (o object) getObject(name string) (object, bool) {
	v, ok := o.get(name)
	if !ok {
		return nil, false
	}
	obj, err := parseObject(v)
	if err != nil {
		return nil, false
	}
	return obj, true
}

// parseObject は JSON のオブジェクトを並び順のまま読む。
func parseObject(b []byte) (object, error) {
	dec := jsontext.NewDecoder(bytes.NewReader(b))
	tok, err := dec.ReadToken()
	if err != nil {
		return nil, err
	}
	if tok.Kind() != '{' {
		return nil, errors.New("JSON のオブジェクトではありません")
	}
	var out object
	for dec.PeekKind() != '}' {
		nameTok, err := dec.ReadToken()
		if err != nil {
			return nil, err
		}
		// トークンは次の読み込みで使えなくなるので先に取り出す
		name := nameTok.String()
		v, err := dec.ReadValue()
		if err != nil {
			return nil, err
		}
		out = append(out, member{name, bytes.Clone(v)})
	}
	if _, err := dec.ReadToken(); err != nil {
		return nil, err
	}
	return out, nil
}

// marshal はインデント付きの JSON にする（Pi の設定ファイルと同じく 2 文字下げ）。
func (o object) marshal() ([]byte, error) {
	var buf bytes.Buffer
	enc := jsontext.NewEncoder(&buf, jsontext.WithIndent("  "))
	if err := enc.WriteToken(jsontext.BeginObject); err != nil {
		return nil, err
	}
	for _, m := range o {
		if err := enc.WriteToken(jsontext.String(m.name)); err != nil {
			return nil, err
		}
		if err := enc.WriteValue(m.value); err != nil {
			return nil, err
		}
	}
	if err := enc.WriteToken(jsontext.EndObject); err != nil {
		return nil, err
	}
	return buf.Bytes(), nil
}

// readObjectFile は path の JSON オブジェクトを読む。ファイルが無ければ空。
func readObjectFile(path string) (object, error) {
	b, err := os.ReadFile(path)
	if errors.Is(err, fs.ErrNotExist) {
		return object{}, nil
	} else if err != nil {
		return nil, err
	}
	if len(bytes.TrimSpace(b)) == 0 {
		return object{}, nil
	}
	o, err := parseObject(b)
	if err != nil {
		return nil, fmt.Errorf("%s を JSON として読めません: %w", filepath.Base(path), err)
	}
	return o, nil
}

// writeObjectFile は path を 0600 で原子的に書き換える（同じディレクトリの一時ファイルから rename）。
func writeObjectFile(path string, o object) (err error) {
	b, err := o.marshal()
	if err != nil {
		return err
	}
	b = append(b, '\n')
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	f, err := os.CreateTemp(dir, "."+filepath.Base(path)+".*.tmp")
	if err != nil {
		return err
	}
	tmp := f.Name()
	defer func() {
		if err != nil {
			_ = os.Remove(tmp)
		}
	}()
	if err := f.Chmod(0o600); err != nil {
		_ = f.Close()
		return err
	}
	if _, err := f.Write(b); err != nil {
		_ = f.Close()
		return err
	}
	if err := f.Sync(); err != nil {
		_ = f.Close()
		return err
	}
	if err := f.Close(); err != nil {
		return err
	}
	return os.Rename(tmp, path)
}
