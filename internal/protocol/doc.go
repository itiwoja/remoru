// Package protocol はホストとクライアントの間でやり取りする WebSocket のメッセージ型。
// 仕様は docs/design/05_api.md。型を変えたら `go generate ./internal/protocol` で
// web/src/protocol.gen.ts を作り直し、生成物もコミットする。
//
// JSON は encoding/json/v2 で読み書きする（nil のスライスも [] で出す）。
package protocol

//go:generate sh -c "cd ../.. && go tool tygo generate"
