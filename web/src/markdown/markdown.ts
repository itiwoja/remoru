import { Lexer, type Token, type Tokens } from "marked";
import { drawMermaid } from "./mermaid";

/**
 * AI の本文（Markdown）を DOM にする（docs/design/01_requirements.md「セキュリティ」）。
 * marked は字句解析（トークン）にだけ使い、要素は自分で組み立てて文字はすべて `textContent` で入れる。
 * Markdown の中の生の HTML は解釈せず、そのまま文字として出す。
 */

/** リンクとして開くのは http・https・mailto だけ。ほかはただの文字にする */
const SAFE_LINK = /^(https?:|mailto:)/i;

/** 元の Markdown（コピーとストリーミングの追記に使う） */
const sources = new WeakMap<HTMLElement, string>();
/** 図の箱のコード。描き直しで同じ図の箱を使い回し、ストリーミング中のちらつきを防ぐ */
const diagramCodes = new WeakMap<HTMLElement, string>();

interface BuildContext extends MarkdownOptions {
  /** 前に描いた図の箱（コード → 箱） */
  reuse: Map<string, HTMLElement[]>;
}

export interface MarkdownOptions {
  /** Mermaid のコードブロックを図にするか。閉じていないブロック（ストリーミングの途中）はいつもコードのまま */
  mermaid?: boolean;
}

/** 本文の要素を作る。`el.textContent` ではなく {@link markdownSource} で元の文字列を取る */
export function createMarkdown(text: string, options: MarkdownOptions = {}): HTMLElement {
  const el = document.createElement("div");
  el.className = "md";
  setMarkdown(el, text, options);
  return el;
}

/** 本文を描き直す（ストリーミングでは全体を毎回解析し直す） */
export function setMarkdown(el: HTMLElement, text: string, options: MarkdownOptions = {}): void {
  sources.set(el, text);
  const reuse = new Map<string, HTMLElement[]>();
  for (const box of Array.from(el.querySelectorAll<HTMLElement>(".mermaid-box"))) {
    const code = diagramCodes.get(box);
    if (code !== undefined) reuse.set(code, [...(reuse.get(code) ?? []), box]);
  }
  const tokens = new Lexer({ gfm: true, breaks: true }).lex(text);
  el.replaceChildren(...blocks(tokens, { ...options, reuse }));
}

export function markdownSource(el: HTMLElement): string {
  return sources.get(el) ?? el.textContent ?? "";
}

function blocks(tokens: Token[], ctx: BuildContext): Node[] {
  const out: Node[] = [];
  for (const t of tokens) {
    const node = block(t as Tokens.Generic, ctx);
    if (node) out.push(node);
  }
  return out;
}

function h<K extends keyof HTMLElementTagNameMap>(tag: K, children: Node[] = []): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  el.append(...children);
  return el;
}

/** フェンスが閉じているか（ストリーミングの途中の図を描かないため） */
function fenceClosed(raw: string): boolean {
  const lines = raw.trimEnd().split("\n");
  if (lines.length < 2) return false;
  const open = /^ {0,3}(`{3,}|~{3,})/.exec(lines[0]);
  if (!open) return true; // インデントのコードブロック
  const last = lines[lines.length - 1].trim();
  return last.startsWith(open[1]) && /^(`+|~+)$/.test(last);
}

function block(t: Tokens.Generic, ctx: BuildContext): Node | null {
  switch (t.type) {
    case "space":
    case "def":
      return null;
    case "heading": {
      const depth = Math.min(Math.max((t as Tokens.Heading).depth, 1), 6);
      return h(`h${depth}` as "h1", inlines(t.tokens));
    }
    case "paragraph":
      return h("p", inlines(t.tokens));
    case "text":
      // リストの項目の中の段落でない文
      return h("p", t.tokens ? inlines(t.tokens) : [document.createTextNode(t.text ?? "")]);
    case "code": {
      const code = t as Tokens.Code;
      const lang = (code.lang ?? "").trim().split(/\s+/)[0].toLowerCase();
      if (lang === "mermaid" && ctx.mermaid && fenceClosed(code.raw)) {
        const old = ctx.reuse.get(code.text)?.shift();
        if (old) return old;
        const box = h("div");
        box.className = "mermaid-box";
        diagramCodes.set(box, code.text);
        void drawMermaid(box, code.text);
        return box;
      }
      const c = h("code");
      c.textContent = code.text;
      if (lang) c.dataset.lang = lang;
      return h("pre", [c]);
    }
    case "blockquote":
      return h("blockquote", blocks(t.tokens ?? [], ctx));
    case "list": {
      const list = t as Tokens.List;
      const el = h(list.ordered ? "ol" : "ul");
      if (list.ordered && typeof list.start === "number" && list.start !== 1) {
        (el as HTMLOListElement).start = list.start;
      }
      for (const item of list.items) {
        const li = h("li");
        if (item.task) {
          const box = h("input");
          box.type = "checkbox";
          box.checked = !!item.checked;
          box.disabled = true;
          li.appendChild(box);
        }
        // 詰めたリスト（loose でない）は段落の p を付けない
        for (const child of item.tokens) {
          if (child.type === "checkbox") continue;
          if (!list.loose && child.type === "text") {
            const tt = child as Tokens.Text;
            li.append(...(tt.tokens ? inlines(tt.tokens) : [document.createTextNode(tt.text)]));
            continue;
          }
          const node = block(child as Tokens.Generic, ctx);
          if (node) li.appendChild(node);
        }
        el.appendChild(li);
      }
      return el;
    }
    case "table": {
      const table = t as Tokens.Table;
      const cell = (tag: "th" | "td", c: Tokens.TableCell) => {
        const el = h(tag, inlines(c.tokens));
        if (c.align) el.style.textAlign = c.align;
        return el;
      };
      const head = h("thead", [h("tr", table.header.map((c) => cell("th", c)))]);
      const body = h("tbody", table.rows.map((row) => h("tr", row.map((c) => cell("td", c)))));
      return h("table", table.rows.length ? [head, body] : [head]);
    }
    case "hr":
      return h("hr");
    case "html":
      // 生の HTML は解釈しない
      return h("p", [document.createTextNode(t.raw)]);
    default:
      return t.raw ? h("p", [document.createTextNode(t.raw)]) : null;
  }
}

function inlines(tokens: Token[] | undefined): Node[] {
  const out: Node[] = [];
  for (const t of tokens ?? []) {
    out.push(inline(t as Tokens.Generic));
  }
  return out;
}

function inline(t: Tokens.Generic): Node {
  switch (t.type) {
    case "text":
      return t.tokens ? h("span", inlines(t.tokens)) : document.createTextNode(t.text ?? "");
    case "escape":
      return document.createTextNode(t.text ?? "");
    case "strong":
      return h("strong", inlines(t.tokens));
    case "em":
      return h("em", inlines(t.tokens));
    case "del":
      return h("del", inlines(t.tokens));
    case "codespan": {
      const c = h("code");
      c.textContent = t.text ?? "";
      return c;
    }
    case "br":
      return h("br");
    case "link": {
      const link = t as Tokens.Link;
      if (!SAFE_LINK.test(link.href)) return h("span", inlines(link.tokens));
      const a = h("a", inlines(link.tokens));
      a.href = link.href;
      a.target = "_blank";
      a.rel = "noopener noreferrer";
      if (link.title) a.title = link.title;
      return a;
    }
    case "image": {
      // 外の画像は読み込まない（CSP でも止まる）。代わりの文字をリンクにする
      const img = t as Tokens.Image;
      const label = img.text || img.href;
      if (!SAFE_LINK.test(img.href)) return document.createTextNode(label);
      const a = h("a");
      a.textContent = label;
      a.href = img.href;
      a.target = "_blank";
      a.rel = "noopener noreferrer";
      return a;
    }
    default:
      // 生の HTML のタグなど
      return document.createTextNode(t.raw ?? "");
  }
}
