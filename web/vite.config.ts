import { defineConfig } from "vite";

export default defineConfig({
  build: {
    outDir: "dist",
    assetsDir: "assets",
    // CSP（default-src 'self'）は data: のフォントを止めるので、小さいフォントも別ファイルにする
    assetsInlineLimit: (file) => (file.endsWith(".ttf") ? false : undefined),
  },
  server: { fs: { allow: [".."] } }, // ../i18n と ../crates/remoru-client/fonts を読むため
});
