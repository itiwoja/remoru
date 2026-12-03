import { describe, expect, it } from "vitest";
import html from "../index.html?raw";

describe("M2 の起動結線", () => {
  it("履歴ビューとシェル UI が同じ起動経路で同時に立ち上がる", async () => {
    const body = html
      .replace(/^[\s\S]*<body>/, "")
      .replace(/<\/body>[\s\S]*$/, "")
      .replace(/<script[\s\S]*?<\/script>/g, "");
    document.body.innerHTML = body;

    const mod = await import("../src/main");
    expect(mod.historyView, "historyView").not.toBeNull();
    expect(mod.ui, "ui").toBeDefined();
    expect(mod.shellUi, "shellUi").toBeDefined();
    expect(mod.filesUi, "filesUi").not.toBeNull();
    expect(mod.connectView, "connectView").toBeDefined();
  });
});
