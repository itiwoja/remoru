import { defineConfig } from "vite";

export default defineConfig({
  build: {
    outDir: "dist",
    assetsDir: "assets",
    // CSP（default-src 'self'）は data: のフォントを止めるので、小さいフォントも別ファイルにする
    assetsInlineLimit: (file) => (/\.(ttf|woff2?)$/.test(file) ? false : undefined),
    // mermaid（図の種類ごとのチャンク）は初めて図を描くときだけ読むので、大きくてもよい
    chunkSizeWarningLimit: 2000,
  },
  server: { fs: { allow: [".."] } }, // ../i18n と ../fonts を読むため
});
