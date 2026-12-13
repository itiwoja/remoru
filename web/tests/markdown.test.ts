import { describe, expect, it, vi } from "vitest";

const drawMermaid = vi.fn(async (box: HTMLElement) => {
  box.dataset.state = "done";
});
vi.mock("../src/markdown/mermaid", () => ({ drawMermaid }));

const { createMarkdown, markdownSource, setMarkdown } = await import("../src/markdown");

const FENCE = "```";

describe("createMarkdown", () => {
  it("見出し・強調・リスト・表を要素にする", () => {
    const el = createMarkdown(
      ["# 題", "", "**太字** と *斜体* と `code`", "", "- a", "- [x] b", "", "| x | y |", "|---|:-:|", "| 1 | 2 |"].join("\n"),
    );
    expect(el.querySelector("h1")?.textContent).toBe("題");
    expect(el.querySelector("strong")?.textContent).toBe("太字");
    expect(el.querySelector("em")?.textContent).toBe("斜体");
    expect(el.querySelector("p > code")?.textContent).toBe("code");
    expect(el.querySelectorAll("ul > li")).toHaveLength(2);
    const box = el.querySelector<HTMLInputElement>("li input[type=checkbox]");
    expect(box?.checked).toBe(true);
    expect(box?.disabled).toBe(true);
    expect(el.querySelector("th")?.textContent).toBe("x");
    expect(el.querySelectorAll("td")[1].style.textAlign).toBe("center");
  });

  it("中の HTML は解釈せず文字のまま出す", () => {
    const el = createMarkdown('<img src=x onerror="alert(1)">\n\nあ<b>い</b>\n\n<script>alert(1)</script>');
    expect(el.querySelector("img, b, script")).toBeNull();
    expect(el.textContent).toContain("<img src=x onerror=\"alert(1)\">");
    expect(el.textContent).toContain("<b>い</b>");
  });

  it("コードブロックは文字のまま。< や & を書き換えない", () => {
    const el = createMarkdown(`${FENCE}ts\nconst a = 1 < 2 && "<b>";\n${FENCE}`);
    const code = el.querySelector("pre > code");
    expect(code?.textContent).toBe('const a = 1 < 2 && "<b>";');
    expect((code as HTMLElement).dataset.lang).toBe("ts");
  });

  it("リンクは http・https・mailto だけ。新しいタブで開く", () => {
    const el = createMarkdown("[ok](https://example.com) [ng](javascript:alert(1)) ![画像](https://example.com/a.png)");
    const links = el.querySelectorAll("a");
    expect(links).toHaveLength(2);
    expect(links[0].getAttribute("href")).toBe("https://example.com");
    expect(links[0].target).toBe("_blank");
    expect(links[0].rel).toBe("noopener noreferrer");
    expect(el.textContent).toContain("ng");
    expect(el.querySelector("img")).toBeNull();
    expect(links[1].textContent).toBe("画像");
  });

  it("段落の中の改行をそのまま改行にする", () => {
    const el = createMarkdown("1行目\n2行目");
    expect(el.querySelector("p br")).not.toBeNull();
  });

  it("元の Markdown を覚えておき、追記で描き直せる", () => {
    const el = createMarkdown("**a");
    setMarkdown(el, markdownSource(el) + "b**");
    expect(markdownSource(el)).toBe("**ab**");
    expect(el.querySelector("strong")?.textContent).toBe("ab");
  });
});

describe("Mermaid のブロック", () => {
  it("閉じたブロックだけ図にする（ストリーミングの途中はコードのまま）", () => {
    drawMermaid.mockClear();
    const open = createMarkdown(`${FENCE}mermaid\ngraph TD\nA-->B`, { mermaid: true });
    expect(open.querySelector(".mermaid-box")).toBeNull();
    expect(open.querySelector("pre > code")?.textContent).toContain("A-->B");
    expect(drawMermaid).not.toHaveBeenCalled();

    const closed = createMarkdown(`${FENCE}mermaid\ngraph TD\nA-->B\n${FENCE}`, { mermaid: true });
    expect(closed.querySelector(".mermaid-box")).not.toBeNull();
    expect(drawMermaid).toHaveBeenCalledWith(expect.any(HTMLElement), "graph TD\nA-->B");
  });

  it("追記で描き直しても、同じ図の箱を使い回して描き直さない", () => {
    drawMermaid.mockClear();
    const el = createMarkdown(`${FENCE}mermaid\ngraph TD\n${FENCE}\n\n続き`, { mermaid: true });
    const box = el.querySelector(".mermaid-box");
    setMarkdown(el, markdownSource(el) + "の文", { mermaid: true });
    expect(el.querySelector(".mermaid-box")).toBe(box);
    expect(drawMermaid).toHaveBeenCalledTimes(1);
    expect(el.textContent).toContain("続きの文");
  });

  it("オプションが無ければ図にしない", () => {
    drawMermaid.mockClear();
    const el = createMarkdown(`${FENCE}mermaid\ngraph TD\n${FENCE}`);
    expect(el.querySelector(".mermaid-box")).toBeNull();
    expect(drawMermaid).not.toHaveBeenCalled();
  });
});
