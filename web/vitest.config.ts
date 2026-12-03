import { defineConfig } from "vitest/config";

export default defineConfig({
  // vite.config.ts と同じく ../ui/mock/client.html?raw を読めるようにする
  server: { fs: { allow: [".."] } },
  test: {
    environment: "happy-dom",
    include: ["tests/**/*.test.ts"],
  },
});
