import { describe, expect, it } from "vitest";
import html from "../index.html?raw";

describe("M2 の起動結線", () => {
  it("3ペイン UI と接続画面が同じページに同居する", async () => {
    const body = html
      .replace(/^[\s\S]*<body>/, "")
      .replace(/<\/body>[\s\S]*$/, "")
      .replace(/<script[\s\S]*?<\/script>/g, "");
    document.body.innerHTML = body;

    await import("../src/main");

    // #9 の 3ペイン枠
    for (const id of [
      "railChat", "sidebar", "projects", "thread",
      "composer", "input", "send", "settings", "conn",
    ]) {
      expect(document.getElementById(id), id).not.toBeNull();
    }
    // #7 の接続画面・切断バナー
    expect(document.querySelector(".conn-shell")).not.toBeNull();
    expect(document.querySelector('[data-role="disconnect-banner"]')).not.toBeNull();
    expect(document.querySelector('[data-role="http-warning"]')).not.toBeNull();
    expect(document.documentElement.lang).toMatch(/^(ja|en)$/);
  });
});
