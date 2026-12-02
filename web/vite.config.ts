import { defineConfig } from "vite";

export default defineConfig({
  build: { outDir: "dist", assetsDir: "assets" },
  server: { fs: { allow: [".."] } }, // ../i18n を読むため
});
