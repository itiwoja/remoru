import type { Key } from "./i18n";
import { iconFile, iconTerminal } from "./icons";
import type { HistMessage, Part } from "../protocol.gen";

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

type ToolPart = Extract<Part, { kind: "tool" }>;
type FileEditPart = Extract<Part, { kind: "file_edit" }>;

/** 作業の行の見出しとアイコン（docs/design/02_ui.md「作業の行」）。Pi の組み込みツールに合わせる */
const TOOL_LABELS: Record<string, { key: Key; file: boolean }> = {
  bash: { key: "chat.ran", file: false },
  read: { key: "chat.toolRead", file: true },
  edit: { key: "chat.toolEdit", file: true },
  write: { key: "chat.toolWrite", file: true },
  grep: { key: "chat.toolSearch", file: false },
  rg: { key: "chat.toolSearch", file: false },
  find: { key: "chat.toolSearch", file: false },
  ls: { key: "chat.toolSearch", file: false },
};

function toolLabel(name: string): { key: Key; file: boolean; known: boolean } {
  const known = Object.prototype.hasOwnProperty.call(TOOL_LABELS, name) ? TOOL_LABELS[name] : null;
  return known ? { ...known, known: true } : { key: "chat.toolOther", file: false, known: false };
}

/**
 * 成功した edit の作業の行で、すぐ後に同じパスの `file_edit` が続くか。
 * そのときは作業の行を出さず「ファイルを編集」のカードだけにする。
 */
export function isToolSupersededByEdit(tool: ToolPart, next: Part | undefined): next is FileEditPart {
  return tool.name === "edit" && tool.state === "done" && next?.kind === "file_edit" && next.path === tool.summary;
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
    step.dataset.toolName = part.name;
    step.dataset.toolSummary = part.summary;

    const label = toolLabel(part.name);
    const head = document.createElement("div");
    head.className = "step-head";
    head.appendChild(label.file ? iconFile() : iconTerminal());
    const grow = document.createElement("span");
    grow.className = "grow";
    grow.textContent = msg(label.key);
    head.appendChild(grow);
    // 見出しで種類が分からないツールだけ、名前を右に出す
    if (!label.known && part.name) {
      const nameEl = document.createElement("span");
      nameEl.className = "hist-tool-name";
      nameEl.textContent = part.name;
      head.appendChild(nameEl);
    }
    step.appendChild(head);

    const body = document.createElement("pre");
    body.className = "step-body";
    const text = part.summary || part.name;
    body.textContent = part.name === "bash" && part.summary ? `$ ${text}` : text;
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
  const parts = m.parts;
  if (parts && parts.length > 0) {
    parts.forEach((part, i) => {
      if (part.kind === "tool" && isToolSupersededByEdit(part, parts[i + 1])) return;
      ai.appendChild(buildPartElement(part, options));
    });
  } else if (m.content) {
    const p = document.createElement("p");
    p.textContent = m.content;
    ai.appendChild(p);
  }
  return ai;
}
