import { describe, expect, it } from "vitest";
import ja from "../../i18n/ja.json";
import en from "../../i18n/en.json";
import { t } from "../src/core";

describe("i18n", () => {
  it("ja と en のキーがそろっている", () => {
    expect(Object.keys(ja).sort()).toEqual(Object.keys(en).sort());
  });

  it("値がすべて文字列", () => {
    for (const [key, value] of Object.entries({ ...ja, ...en })) {
      expect(typeof value, key).toBe("string");
    }
  });

  it("t() が言語ごとの文言を返す", () => {
    expect(t("ja", "chat.send")).toBe("送信");
    expect(t("en", "chat.send")).toBe("Send");
  });

  it("M2 の画面で使うキーが揃っている", () => {
    const required = [
      "conn.title", "conn.token", "conn.remember", "conn.disconnected",
      "conn.superseded", "conn.reconnectHere", "conn.httpWarning",
      "sidebar.projects", "sidebar.addProject", "pane.resizeHint",
      "repo.addTitle", "repo.url", "repo.cloneFailed", "repo.deleteWarning",
      "tree.createTitle", "tree.exists", "tree.openExisting",
      "settings.title", "settings.tabExtensions", "settings.forgetToken",
      "chat.placeholder", "chat.shellAbort", "chat.shellRunning",
      "shell.mode", "shell.exit", "shell.truncated",
      "hist.loadMore", "hist.reloading",
    ] as const;
    for (const key of required) {
      expect(ja, `ja: ${key}`).toHaveProperty(key);
      expect(en, `en: ${key}`).toHaveProperty(key);
    }
  });
});
