import { t, type Lang } from "../core/i18n";

/**
 * Mermaid のコードを図にする（docs/design/03_architecture.md「Web」）。
 * mermaid は大きいので、初めて図を描くときに別のチャンクとして読み込む。
 * できた SVG は DOM に差し込まず、`data:` の `<img>` として見せる。
 * 画像の中ではスクリプトが動かず、CSP（`style-src` を許していない）も緩めずに済む。
 */

type Mermaid = typeof import("mermaid").default;

let loading: Promise<Mermaid> | null = null;
let seq = 0;
/** 同じ図を描き直さない（ストリーミングで本文を描き直すたびに呼ばれる） */
const cache = new Map<string, Promise<string>>();
const CACHE_MAX = 64;

/** 測るときと画像の中で同じ字形になるよう、どちらにもある総称のフォントにする */
const FONT = "sans-serif";

function isDark(): boolean {
  const theme = document.documentElement.dataset.theme;
  if (theme === "dark") return true;
  if (theme === "light") return false;
  return typeof matchMedia === "function" && matchMedia("(prefers-color-scheme: dark)").matches;
}

function load(): Promise<Mermaid> {
  loading ??= import("mermaid").then(
    (m) => m.default,
    (err: unknown) => {
      loading = null;
      throw err;
    },
  );
  return loading;
}

/** SVG の文字列を、大きさを決めた `data:` の URL にする */
function toDataUrl(svg: string): string {
  const doc = new DOMParser().parseFromString(svg, "image/svg+xml");
  const root = doc.documentElement;
  const vb = root.getAttribute("viewBox")?.split(/[\s,]+/).map(Number);
  if (vb && vb.length === 4 && vb.every(Number.isFinite)) {
    root.setAttribute("width", String(Math.ceil(vb[2])));
    root.setAttribute("height", String(Math.ceil(vb[3])));
  }
  root.removeAttribute("style");
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(new XMLSerializer().serializeToString(root))}`;
}

async function render(code: string, dark: boolean): Promise<string> {
  const mermaid = await load();
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: "strict",
    theme: dark ? "dark" : "default",
    fontFamily: FONT,
    // foreignObject の HTML の文字は画像の中で測り直されずにはみ出すので、SVG の文字にする
    htmlLabels: false,
    flowchart: { htmlLabels: false },
  });
  // 文字を測る間だけ置く入れ物。CSSOM で書くスタイルは CSP に止められない
  const host = document.createElement("div");
  host.style.position = "fixed";
  host.style.left = "-10000px";
  host.style.top = "0";
  host.style.fontFamily = FONT;
  host.style.fontSize = "16px";
  document.body.appendChild(host);
  try {
    const { svg } = await mermaid.render(`mmd-${++seq}`, code, host);
    return toDataUrl(svg);
  } finally {
    host.remove();
  }
}

function cached(code: string): Promise<string> {
  const key = `${isDark() ? "d" : "l"}\n${code}`;
  let p = cache.get(key);
  if (!p) {
    p = render(code, isDark());
    p.catch(() => cache.delete(key));
    cache.set(key, p);
    if (cache.size > CACHE_MAX) cache.delete(cache.keys().next().value as string);
  }
  return p;
}

/** 描いた図の元のコード（テーマが変わったら描き直す） */
const codes = new WeakMap<HTMLElement, string>();
let watching = false;

function redrawAll(): void {
  for (const box of Array.from(document.querySelectorAll<HTMLElement>(".mermaid-box"))) {
    const code = codes.get(box);
    if (code !== undefined) void drawMermaid(box, code);
  }
}

function watchTheme(): void {
  if (watching) return;
  watching = true;
  new MutationObserver(redrawAll).observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
  if (typeof matchMedia === "function") matchMedia("(prefers-color-scheme: dark)").addEventListener("change", redrawAll);
}

/** box に図を入れる。描けなければ、その場に理由とコードを出す */
export async function drawMermaid(box: HTMLElement, code: string): Promise<void> {
  watchTheme();
  codes.set(box, code);
  if (!box.firstChild) box.dataset.state = "loading";
  try {
    const url = await cached(code);
    const img = document.createElement("img");
    img.alt = code;
    img.src = url;
    box.replaceChildren(img);
    box.dataset.state = "done";
  } catch (err) {
    const lang = (document.documentElement.lang === "en" ? "en" : "ja") as Lang;
    const note = document.createElement("div");
    note.className = "mermaid-error";
    note.textContent = t(lang, "chat.mermaidFailed");
    const detail = document.createElement("pre");
    detail.textContent = err instanceof Error ? err.message : String(err);
    const src = document.createElement("pre");
    const c = document.createElement("code");
    c.textContent = code;
    src.appendChild(c);
    box.replaceChildren(note, detail, src);
    box.dataset.state = "failed";
  }
}
