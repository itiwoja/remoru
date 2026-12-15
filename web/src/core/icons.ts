/**
 * 画面で使う SVG アイコン。どれも 24×24・線画（stroke）で、`aria-hidden` を付ける。
 * 形は文字列なら path の `d`、オブジェクトなら任意の要素（circle・rect など）。
 */

const SVG_NS = "http://www.w3.org/2000/svg";

export type IconShape = string | { tag: "path" | "circle" | "rect"; attrs: Record<string, string> };

export interface IconOptions {
  cls?: string;
  strokeWidth?: string;
}

export function createSvgIcon(shapes: ReadonlyArray<IconShape>, options: IconOptions = {}): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", options.strokeWidth ?? "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  if (options.cls) svg.setAttribute("class", options.cls);
  for (const shape of shapes) {
    if (typeof shape === "string") {
      const p = document.createElementNS(SVG_NS, "path");
      p.setAttribute("d", shape);
      svg.appendChild(p);
    } else {
      const el = document.createElementNS(SVG_NS, shape.tag);
      for (const [k, v] of Object.entries(shape.attrs)) el.setAttribute(k, v);
      svg.appendChild(el);
    }
  }
  return svg;
}

export const iconChev = () => createSvgIcon(["m9 6 6 6-6 6"], { cls: "chev" });
export const iconRepo = () =>
  createSvgIcon([
    "M4 19.5v-15A2.5 2.5 0 0 1 6.5 2H19a1 1 0 0 1 1 1v18a1 1 0 0 1-1 1H6.5a1 1 0 0 1 0-5H20",
    "M9 7h6",
  ]);
export const iconBranch = () =>
  createSvgIcon([
    { tag: "circle", attrs: { cx: "6", cy: "6", r: "2" } },
    { tag: "circle", attrs: { cx: "6", cy: "18", r: "2" } },
    { tag: "circle", attrs: { cx: "18", cy: "8", r: "2" } },
    "M6 8v8M18 10c0 4-6 3-10 7",
  ]);
export const iconIssue = () =>
  createSvgIcon([
    { tag: "circle", attrs: { cx: "12", cy: "12", r: "9" } },
    { tag: "circle", attrs: { cx: "12", cy: "12", r: "1.5" } },
  ]);
/** プロジェクトの行の「Issue・プルリクエストを見る」ボタン（クリップボードに一覧） */
export const iconIssueBoard = () =>
  createSvgIcon([
    { tag: "rect", attrs: { x: "8", y: "2", width: "8", height: "4", rx: "1" } },
    "M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2",
    "M12 11h4M12 16h4M8 11h.01M8 16h.01",
  ]);
export const iconPull = () =>
  createSvgIcon([
    { tag: "circle", attrs: { cx: "6", cy: "6", r: "2" } },
    { tag: "circle", attrs: { cx: "6", cy: "18", r: "2" } },
    { tag: "circle", attrs: { cx: "18", cy: "18", r: "2" } },
    "M6 8v8M18 16V9a3 3 0 0 0-3-3h-4M13 3l-3 3 3 3",
  ]);
export const iconComment = () =>
  createSvgIcon(["M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2Z"]);
export const iconPlus = () => createSvgIcon(["M12 5v14M5 12h14"]);
export const iconTrash = () => createSvgIcon(["M3 6h18M8 6V4h8v2M6 6l1 14h10l1-14"]);
export const iconFile = () =>
  createSvgIcon(["M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8Z", "M14 3v5h5"]);
export const iconFolder = () =>
  createSvgIcon(["M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z"]);
export const iconClose = () => createSvgIcon(["M18 6 6 18M6 6l12 12"]);
export const iconTerminal = () => createSvgIcon(["m4 17 6-6-6-6M12 19h8"]);
export const iconSendArrow = () => createSvgIcon(["M12 19V5M5 12l7-7 7 7"], { strokeWidth: "2.5" });
export const iconCopy = () =>
  createSvgIcon([
    { tag: "rect", attrs: { x: "9", y: "9", width: "12", height: "12", rx: "2" } },
    "M5 15H4a1 1 0 0 1-1-1V4a1 1 0 0 1 1-1h10a1 1 0 0 1 1 1v1",
  ]);
export const iconChevDown = () => createSvgIcon(["m6 9 6 6 6-6"], { cls: "chev-sm" });
export const iconCheck = () => createSvgIcon(["M20 6 9 17l-5-5"]);
export const iconEdit = () => createSvgIcon(["M12 20h9", "M16.5 3.5a2.1 2.1 0 1 1 3 3L7 19l-4 1 1-4Z"]);
export const iconResend = () =>
  createSvgIcon([
    "M3 12a9 9 0 0 1 15.5-6.2L21 8",
    "M21 3v5h-5",
    "M21 12a9 9 0 0 1-15.5 6.2L3 16",
    "M3 21v-5h5",
  ]);
