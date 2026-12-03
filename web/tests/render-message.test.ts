import { describe, expect, it } from "vitest";
import { t, type Key } from "../src/i18n";
import type { HistMessage, Part } from "../src/protocol.gen";
import {
  buildMessageElement,
  buildPartElement,
  errorMessageKey,
  setErrorText,
} from "../src/render-message";

const msg = (key: Key) => t("ja", key);

function aiMessage(content: string, parts: Part[] | null): HistMessage {
  return {
    seq: 7,
    role: "assistant",
    kind: "chat",
    content,
    harness: "pi",
    model: "opus",
    effort: "medium",
    status: "complete",
    exitCode: null,
    outputBytes: null,
    outputTruncated: null,
    createdAt: "2026-12-02T00:00:00Z",
    parts,
  };
}

describe("render-message: errorMessageKey", () => {
  it("既知の code は対応するキーを返す", () => {
    expect(errorMessageKey("SEQ_TOO_OLD")).toBe("error.seqTooOld");
    expect(errorMessageKey("NOT_FOUND")).toBe("error.notFound");
    expect(errorMessageKey("AUTH_FAILED")).toBe("error.authFailed");
    expect(errorMessageKey("INTERNAL")).toBe("error.internal");
  });

  it("未知の code・null・undefined・プロトタイプ由来の名前は error.unknown を返す", () => {
    expect(errorMessageKey("SOMETHING_NEW")).toBe("error.unknown");
    expect(errorMessageKey(null)).toBe("error.unknown");
    expect(errorMessageKey(undefined)).toBe("error.unknown");
    expect(errorMessageKey("")).toBe("error.unknown");
    expect(errorMessageKey("toString")).toBe("error.unknown");
  });
});

describe("render-message: setErrorText", () => {
  it("本文に文言、title にホストの生 message を入れ、生 message が無ければ title を消す", () => {
    const el = document.createElement("div");
    const raw = "<b>raw</b> host message";
    setErrorText(el, msg(errorMessageKey("NOT_FOUND")), raw);
    expect(el.textContent).toBe(t("ja", "error.notFound"));
    expect(el.getAttribute("title")).toBe(raw);
    expect(el.textContent).not.toContain("raw");
    expect(el.querySelector("b")).toBeNull();

    setErrorText(el, msg("error.unknown"), null);
    expect(el.textContent).toBe(t("ja", "error.unknown"));
    expect(el.hasAttribute("title")).toBe(false);
  });
});

describe("render-message: ツールのパート", () => {
  it("ツール名を .hist-tool-name に出す", () => {
    const el = buildPartElement(
      { kind: "tool", toolId: "t1", name: "read_file", summary: "src/main.ts", state: "done" },
      { msg },
    );
    const nameEl = el.querySelector<HTMLElement>(".hist-tool-name");
    expect(nameEl).not.toBeNull();
    expect(nameEl!.textContent).toBe("read_file");
    expect(el.querySelector(".step-body")!.textContent).toBe("src/main.ts");
  });
});

describe("render-message: XSS", () => {
  it("AI テキストに <img onerror> を入れても要素にならず文字列で出る", () => {
    const payload = '<img src=x onerror="window.__xss=1"><script>window.__xss=2</script>';
    const withParts = buildMessageElement(
      aiMessage(payload, [
        { kind: "text", text: payload },
        { kind: "tool", toolId: "t1", name: payload, summary: payload, state: "done" },
      ]),
      { msg },
    );
    expect(withParts.querySelector("img")).toBeNull();
    expect(withParts.querySelector("script")).toBeNull();
    expect(withParts.querySelector(".hist-part-text")!.textContent).toBe(payload);
    expect(withParts.querySelector(".hist-tool-name")!.textContent).toBe(payload);

    const contentOnly = buildMessageElement(aiMessage(payload, null), { msg });
    expect(contentOnly.querySelector("img")).toBeNull();
    expect(contentOnly.textContent).toBe(payload);
    expect((window as unknown as { __xss?: unknown }).__xss).toBeUndefined();
  });
});
