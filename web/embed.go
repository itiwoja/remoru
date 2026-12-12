// Package web は Web クライアントのビルド成果物（web/dist）をホストのバイナリに埋め込む。
// 先に `npm run build` で dist を作る。dist/.gitkeep は、ビルド前でも Go のビルドが通るように置いてある。
package web

import (
	"embed"
	"io/fs"
)

//go:embed all:dist
var dist embed.FS

// Dist は web/dist の中身（index.html・assets/…）。
func Dist() fs.FS {
	sub, err := fs.Sub(dist, "dist")
	if err != nil {
		panic(err)
	}
	return sub
}
