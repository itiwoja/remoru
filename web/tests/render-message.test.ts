import { describe, expect, it } from "vitest";
import { t, type Key } from "../src/core";
import type { HistMessage, Part } from "../src/protocol.gen";
import {
  buildMessageElement,
  buildPartElement,
  errorMessageKey,
  setErrorText,
} from "../src/core";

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
  it("Pi の組み込みツールは見出しとアイコンで種類を出し、ツール名は出さない。bash の本文には $ を付ける", () => {
    const cases: Array<[string, string, boolean]> = [
      ["bash", "chat.ran", false],
      ["read", "chat.toolRead", true],
      ["edit", "chat.toolEdit", true],
      ["write", "chat.toolWrite", true],
      ["grep", "chat.toolSearch", false],
      ["rg", "chat.toolSearch", false],
      ["find", "chat.toolSearch", false],
      ["ls", "chat.toolSearch", false],
    ];
    for (const [name, key, fileIcon] of cases) {
      const el = buildPartElement(
        { kind: "tool", toolId: "t1", name, summary: "src/main.ts", state: "done" },
        { msg },
      );
      expect(el.querySelector(".step-head .grow")!.textContent, name).toBe(t("ja", key as Key));
      expect(el.querySelector(".hist-tool-name"), name).toBeNull();
      // ファイルのアイコンは iconFile、ほかは iconTerminal（線の形で見分ける）
      const svg = el.querySelector(".step-head svg")!.innerHTML;
      expect(svg.includes("M14 3v5h5"), name).toBe(fileIcon);
      expect(el.querySelector(".step-body")!.textContent, name).toBe(
        name === "bash" ? "$ src/main.ts" : "src/main.ts",
      );
    }
  });

  it("edit が成功してすぐ後に同じパスの file_edit が続くときは、作業の行を出さずカードだけにする", () => {
    const edit = (state: "done" | "failed", summary = "README.md"): Part => ({
      kind: "tool",
      toolId: "t1",
      name: "edit",
      summary,
      state,
    });
    const fileEdit: Part = { kind: "file_edit", path: "README.md", added: 1, removed: 0 };

    const merged = buildMessageElement(aiMessage("", [edit("done"), fileEdit]), { msg });
    expect(merged.querySelectorAll('[data-part-kind="tool"]')).toHaveLength(0);
    expect(merged.querySelectorAll('[data-part-kind="file_edit"]')).toHaveLength(1);

    // 失敗した edit・別のパス・file_edit が続かないときは作業の行を残す
    for (const parts of [
      [edit("failed"), fileEdit],
      [edit("done", "src/other.ts"), fileEdit],
      [edit("done")],
    ]) {
      const el = buildMessageElement(aiMessage("", parts), { msg });
      expect(el.querySelectorAll('[data-part-kind="tool"]')).toHaveLength(1);
    }
  });

  it("知らないツールは「作業」と出し、ツール名を .hist-tool-name に出す", () => {
    const el = buildPartElement(
      { kind: "tool", toolId: "t1", name: "read_file", summary: "src/main.ts", state: "done" },
      { msg },
    );
    expect(el.querySelector(".step-head .grow")!.textContent).toBe(t("ja", "chat.toolOther"));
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

describe("render-message: 会話の要約", () => {
  const compaction: Part = { kind: "compaction", reason: "manual", summary: "<b>要約</b>", tokensBefore: 152000, tokensAfter: 31400 };

  it("compaction パートは区切りのボタンで、押すと要約の本文（文字列）を開閉する", () => {
    const el = buildPartElement(compaction, { msg });
    const head = el.querySelector<HTMLButtonElement>("button.compaction-head")!;
    expect(head.textContent).toBe(`${t("ja", "chat.compacted")} · 約 152k → 31k トークン`);
    const body = el.querySelector<HTMLElement>(".compaction-body")!;
    expect(body.hidden).toBe(true);
    expect(body.textContent).toBe("<b>要約</b>");
    expect(body.querySelector("b")).toBeNull();
    head.click();
    expect(body.hidden).toBe(false);
    expect(head.getAttribute("aria-expanded")).toBe("true");
    head.click();
    expect(body.hidden).toBe(true);
  });

  it("Pi が自分から要約したときは別の文言。トークン数が分からなければ出さない", () => {
    const el = buildPartElement({ ...compaction, reason: "threshold", tokensBefore: null, tokensAfter: null }, { msg });
    expect(el.querySelector(".compaction-head")?.textContent).toBe(t("ja", "chat.compactedAuto"));
    const partial = buildPartElement({ ...compaction, tokensBefore: 900, tokensAfter: null }, { msg });
    expect(partial.querySelector(".compaction-head")?.textContent).toContain("約 900 → ? トークン");
  });

  it("要約だけの実行（kind: compact）は、結果・実行中・失敗・停止をカードに出し、指示の文は出さない", () => {
    const base: HistMessage = { ...aiMessage("コードに絞る", null), kind: "compact" };
    const done = buildMessageElement({ ...base, parts: [compaction] }, { msg });
    expect(done.dataset.kind).toBe("compact");
    expect(done.querySelector("button.compaction-head")).not.toBeNull();
    expect(done.textContent).not.toContain("コードに絞る");

    const running = buildMessageElement({ ...base, status: "running", parts: [] }, { msg });
    expect(running.textContent).toBe(t("ja", "chat.compactRunning"));
    expect(running.querySelector('[role="status"]')).not.toBeNull();
    const failed = buildMessageElement({ ...base, status: "failed", parts: [] }, { msg });
    expect(failed.textContent).toBe(t("ja", "chat.compactFailed"));
    expect(failed.querySelector('[data-state="failed"]')).not.toBeNull();
    const aborted = buildMessageElement({ ...base, status: "interrupted", parts: [] }, { msg });
    expect(aborted.textContent).toBe(t("ja", "chat.compactAborted"));
  });

  it("AI の返答の途中の compaction パートも同じカードで描く", () => {
    const el = buildMessageElement(aiMessage("", [{ kind: "text", text: "前" }, { ...compaction, reason: "overflow" }, { kind: "text", text: "後" }]), { msg });
    expect(Array.from(el.children).map((c) => (c as HTMLElement).dataset.partKind)).toEqual(["text", "compaction", "text"]);
  });
});

describe("render-message: 区切って保存された本文", () => {
  it("続けて並んだ本文のパートは 1 つの Markdown として描く（コードブロック・表が途中で割れない）", () => {
    const parts: Part[] = [
      { kind: "text", text: "例です。\n\n```ts\nconst a" },
      { kind: "text", text: " = 1;\n```\n\n| a | b |\n|---|" },
      { kind: "text", text: "---|\n| 1 | 2 |\n" },
      { kind: "tool", toolId: "t1", name: "bash", summary: "ls", state: "done" },
      { kind: "text", text: "おわり" },
    ];
    const el = buildMessageElement(aiMessage("", parts), { msg });
    expect(Array.from(el.children).map((c) => (c as HTMLElement).dataset.partKind)).toEqual(["text", "tool", "text"]);
    const first = el.children[0] as HTMLElement;
    expect(first.querySelector("pre code")?.textContent).toBe("const a = 1;");
    expect(first.querySelectorAll("table td").length).toBe(2);
  });
});
