import type { Key } from "./i18n";
import type { ErrorCode, HistMessage, Part } from "./protocol.gen";

/**
 * チャット履歴（`HistMessage`）の描画と整列を 1 か所にまとめる。
 * AI の出力・ファイルパスはすべて `textContent` で描き、HTML として解釈しない。
 */

export interface RenderMessageOptions {
  /** i18n の文言を返す */
  msg: (key: Key) => string;
  /** ファイル編集カードのファイル名を押したとき */
  onOpenFile?: (path: string) => void;
  /** シェル実行カードを差し替える（cwd・exit code の色付きカードなど） */
  renderShellMessage?: (message: HistMessage) => HTMLElement;
}

const SVG_NS = "http://www.w3.org/2000/svg";

function createSvgIcon(paths: Array<{ d: string }>): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  for (const item of paths) {
    const p = document.createElementNS(SVG_NS, "path");
    p.setAttribute("d", item.d);
    svg.appendChild(p);
  }
  return svg;
}

const iconTerminal = () => createSvgIcon([{ d: "m4 17 6-6-6-6M12 19h8" }]);
const iconFile = () =>
  createSvgIcon([
    { d: "M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8Z" },
    { d: "M14 3v5h5" },
  ]);

/**
 * メッセージ配列を `seq` 昇順（画面の古い→新しい順）に整列し、重複 `seq` を除く。
 */
export function sortAscendingUnique(list: ReadonlyArray<HistMessage>): HistMessage[] {
  const bySeq = new Map<number, HistMessage>();
  for (const m of list) {
    bySeq.set(m.seq, m);
  }
  return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
}

/**
 * `hist.more` で届いた古いメッセージを既存メッセージの先頭に統合する。
 * 同じ `seq` は既存側を優先する。
 */
export function mergeOlderMessages(
  older: ReadonlyArray<HistMessage>,
  existing: ReadonlyArray<HistMessage>,
): HistMessage[] {
  const bySeq = new Map<number, HistMessage>();
  for (const m of older) {
    bySeq.set(m.seq, m);
  }
  for (const m of existing) {
    bySeq.set(m.seq, m);
  }
  return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
}

export function buildPartElement(part: Part, options: RenderMessageOptions): HTMLElement {
  const { msg, onOpenFile } = options;

  if (part.kind === "text") {
    const p = document.createElement("p");
    p.className = "hist-part-text";
    p.dataset.partKind = "text";
    p.textContent = part.text;
    return p;
  }

  if (part.kind === "tool") {
    const step = document.createElement("div");
    step.className = "step";
    step.dataset.partKind = "tool";
    step.dataset.toolId = part.toolId;
    step.dataset.toolState = part.state;

    const head = document.createElement("div");
    head.className = "step-head";
    head.appendChild(iconTerminal());
    const grow = document.createElement("span");
    grow.className = "grow";
    grow.textContent = msg("chat.ran");
    head.appendChild(grow);
    if (part.name) {
      const nameEl = document.createElement("span");
      nameEl.className = "hist-tool-name";
      nameEl.textContent = part.name;
      head.appendChild(nameEl);
    }
    step.appendChild(head);

    const body = document.createElement("pre");
    body.className = "step-body";
    body.textContent = part.summary || part.name;
    step.appendChild(body);
    return step;
  }

  const step = document.createElement("div");
  step.className = "step";
  step.dataset.partKind = "file_edit";

  const head = document.createElement("div");
  head.className = "step-head";
  head.appendChild(iconFile());
  const grow = document.createElement("span");
  grow.className = "grow";
  grow.textContent = msg("chat.edited");
  head.appendChild(grow);

  const addSpan = document.createElement("span");
  addSpan.className = "add";
  addSpan.textContent = `+${part.added}`;
  const delSpan = document.createElement("span");
  delSpan.className = "del";
  delSpan.textContent = `−${part.removed}`;
  head.appendChild(addSpan);
  head.appendChild(delSpan);
  step.appendChild(head);

  const fileBtn = document.createElement("button");
  fileBtn.type = "button";
  fileBtn.className = "diff-file";
  fileBtn.dataset.file = part.path;
  const fileName = document.createElement("span");
  fileName.className = "grow";
  fileName.textContent = part.path;
  const fileAdd = document.createElement("span");
  fileAdd.className = "add";
  fileAdd.textContent = `+${part.added}`;
  const fileDel = document.createElement("span");
  fileDel.className = "del";
  fileDel.textContent = `−${part.removed}`;
  fileBtn.appendChild(fileName);
  fileBtn.appendChild(fileAdd);
  fileBtn.appendChild(fileDel);
  if (onOpenFile) {
    fileBtn.dataset.fileBound = "1";
    fileBtn.addEventListener("click", () => {
      onOpenFile(part.path);
    });
  }
  step.appendChild(fileBtn);
  return step;
}

export function buildMessageElement(m: HistMessage, options: RenderMessageOptions): HTMLElement {
  if (m.kind === "shell") {
    if (options.renderShellMessage) {
      const custom = options.renderShellMessage(m);
      if (!custom.dataset.seq) {
        custom.dataset.seq = String(m.seq);
      }
      return custom;
    }
    // ライブ実行のカードがない場合も、保存済みの終了情報を表示する。
    const card = document.createElement("div");
    card.className = "msg-shell hist-shell-fallback";
    card.dataset.seq = String(m.seq);
    card.dataset.kind = "shell";
    const head = document.createElement("div");
    head.className = "shell-head";
    const prompt = document.createElement("span");
    prompt.className = "prompt";
    prompt.textContent = "$";
    const cmd = document.createElement("span");
    cmd.className = "cmd";
    cmd.textContent = m.content;
    head.appendChild(prompt);
    head.appendChild(cmd);
    const status = document.createElement("span");
    if (m.exitCode !== null) {
      status.className = `shell-status ${m.exitCode === 0 ? "ok" : "err"}`;
      status.textContent = options.msg("shell.exit").replace("{code}", String(m.exitCode));
    } else if (m.status === "running") {
      status.className = "shell-status running";
      status.textContent = options.msg("shell.running");
    } else if (m.status === "interrupted") {
      status.className = "shell-status err";
      status.textContent = options.msg("shell.aborted");
    }
    if (status.textContent) head.appendChild(status);
    card.appendChild(head);
    return card;
  }

  if (m.role === "user") {
    const wrap = document.createElement("div");
    wrap.className = "msg-user-wrap";
    wrap.dataset.seq = String(m.seq);
    const bubble = document.createElement("div");
    bubble.className = "msg-user";
    bubble.textContent = m.content;
    wrap.appendChild(bubble);
    return wrap;
  }

  const ai = document.createElement("div");
  ai.className = "msg-ai";
  ai.dataset.seq = String(m.seq);
  if (m.parts && m.parts.length > 0) {
    for (const part of m.parts) {
      ai.appendChild(buildPartElement(part, options));
    }
  } else if (m.content) {
    const p = document.createElement("p");
    p.textContent = m.content;
    ai.appendChild(p);
  }
  return ai;
}

const ERROR_KEYS: Record<ErrorCode, Key> = {
  AUTH_FAILED: "error.authFailed",
  PROTOCOL_VERSION_MISMATCH: "error.protocolMismatch",
  SUPERSEDED: "error.superseded",
  INVALID_PARAM: "error.invalidParam",
  NOT_FOUND: "error.notFound",
  CLONE_FAILED: "error.cloneFailed",
  HARNESS_NOT_SIGNED_IN: "error.harnessNotSignedIn",
  HARNESS_UNAVAILABLE: "error.harnessUnavailable",
  FILE_CONFLICT: "error.fileConflict",
  SESSION_EXISTS: "error.sessionExists",
  SEQ_TOO_OLD: "error.seqTooOld",
  INTERNAL: "error.internal",
};

/**
 * ホストのエラーコードから画面に出す文言のキーを選ぶ。未知のコードは汎用キー。
 * ホストの生の `message` は画面本文に出さず、`title` 属性などの補足にだけ使う。
 */
export function errorMessageKey(code: string | null | undefined): Key {
  if (code && Object.prototype.hasOwnProperty.call(ERROR_KEYS, code)) {
    return ERROR_KEYS[code as ErrorCode];
  }
  return "error.unknown";
}

/**
 * エラー表示要素に、コード別の文言を本文、ホストの生メッセージを `title` に設定する。
 */
export function setErrorText(
  el: HTMLElement,
  text: string,
  rawMessage: string | null | undefined,
): void {
  el.textContent = text;
  if (rawMessage) {
    el.title = rawMessage;
  } else {
    el.removeAttribute("title");
  }
}
