package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
)

// ErrorDetails は ErrorBody.Details に入れる値（FileConflictDetails・SessionExistsDetails・
// CloneFailedDetails）を JSON にする。JSON では形で見分ける共用体なので、
// TS の定義は tygo.yaml の frontmatter に手で書く。
func ErrorDetails(v any) jsontext.Value {
	b, err := json.Marshal(v)
	if err != nil {
		panic("protocol: details must be marshalable: " + err.Error())
	}
	return b
}
