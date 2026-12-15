// 実行中の AI の返答（ライブカード）の DOM。実行の状態の切り替えは chat-ui が持つ
import { markdownSource, setMarkdown } from "../markdown";
import { buildPartElement, fillUserBubble, isToolSupersededByEdit, type Key } from "../core";
import type { HarnessKind, Part, ToolState } from "../protocol.gen";
import { parsePositiveSeq } from "./guards";

export interface LiveChatRun {
  sessionId: string;
  runId: string | null;
  harness: HarnessKind | null;
  cardEl: HTMLElement;
  thinkingEl: HTMLElement;
  thinkLabelEl: HTMLElement;
  thinkStepEl: HTMLElement;
  userBubbleEl: HTMLElement | null;
  abortPending: boolean;
  abortRequested: boolean;
  rewindFromSeq: number | null;
  pendingRewindEls: HTMLElement[];
  /** 要約だけの実行 */
  compact: boolean;
}

export interface LiveRunInit {
  sessionId: string;
  runId: string | null;
  harness: HarnessKind | null;
  /** 送った文（再接続で取り戻した実行・要約は null で、吹き出しを出さない） */
  userText: string | null;
  rewindFromSeq?: number | null;
  pendingRewindEls?: HTMLElement[];
  compact?: boolean;
  imageCount?: number;
}

/** 「考え中…」の文言（言語を変えたときも呼ぶ） */
export function setThinkingLabel(run: Pick<LiveChatRun, "thinkLabelEl" | "compact">, msg: (key: Key) => string): void {
  run.thinkLabelEl.textContent = msg(run.compact ? "chat.compactRunning" : "chat.thinking");
  const dots = document.createElement("span");
  dots.className = "think-dots";
  dots.setAttribute("aria-hidden", "true");
  run.thinkLabelEl.appendChild(dots);
}

/** 送った文の吹き出しと、考え中のライブカードを inner の末尾に足す */
export function appendLiveRun(
  inner: HTMLElement,
  init: LiveRunInit,
  msg: (key: Key) => string,
  imageLabel: (n: number) => string,
): LiveChatRun {
  const { sessionId, runId, userText } = init;
  const compact = init.compact ?? false;
  let userBubbleEl: HTMLElement | null = null;

  if (userText !== null) {
    userBubbleEl = document.createElement("div");
    userBubbleEl.className = "msg-user-wrap";
    userBubbleEl.dataset.chatLiveUser = "1";
    userBubbleEl.dataset.sessionId = sessionId;
    const bubble = document.createElement("div");
    bubble.className = "msg-user";
    fillUserBubble(userBubbleEl, bubble, userText, imageLabel, init.imageCount ?? 0);
    userBubbleEl.appendChild(bubble);
    inner.appendChild(userBubbleEl);
  }

  const cardEl = document.createElement("div");
  cardEl.className = "msg-ai";
  cardEl.dataset.chatLive = "1";
  cardEl.dataset.sessionId = sessionId;
  cardEl.dataset.runId = runId ?? "";
  if (compact) cardEl.dataset.compact = "1";

  const thinkingEl = document.createElement("div");
  thinkingEl.className = "thinking";
  thinkingEl.setAttribute("role", "status");
  thinkingEl.dataset.role = "chat-thinking";

  const bars = document.createElement("div");
  bars.className = "think-bars";
  bars.setAttribute("aria-hidden", "true");
  for (let i = 0; i < 4; i += 1) {
    bars.appendChild(document.createElement("span"));
  }

  const body = document.createElement("div");
  body.className = "think-body";

  const thinkLabelEl = document.createElement("div");
  thinkLabelEl.className = "think-label";
  setThinkingLabel({ thinkLabelEl, compact }, msg);

  const thinkStepEl = document.createElement("div");
  thinkStepEl.className = "think-step";

  body.append(thinkLabelEl, thinkStepEl);
  thinkingEl.append(bars, body);
  cardEl.appendChild(thinkingEl);
  inner.appendChild(cardEl);

  return {
    sessionId,
    runId,
    harness: init.harness,
    cardEl,
    thinkingEl,
    thinkLabelEl,
    thinkStepEl,
    userBubbleEl,
    abortPending: false,
    abortRequested: false,
    rewindFromSeq: init.rewindFromSeq ?? null,
    pendingRewindEls: init.pendingRewindEls ?? [],
    compact,
  };
}

/** chat.chunk の 1 片をライブカードへ足す（考え中の表示の直前に積む） */
export function applyChunkPart(
  run: LiveChatRun,
  part: Part,
  renderOpts: { msg: (key: Key) => string; onOpenFile: (path: string) => void },
): void {
  if (part.kind === "text") {
    const lastBeforeThinking = run.thinkingEl.previousElementSibling as HTMLElement | null;
    if (lastBeforeThinking && lastBeforeThinking.dataset.partKind === "text") {
      setMarkdown(lastBeforeThinking, markdownSource(lastBeforeThinking) + part.text, { mermaid: true });
    } else {
      run.cardEl.insertBefore(buildPartElement(part, renderOpts), run.thinkingEl);
    }
    return;
  }

  if (part.kind === "tool") {
    const existing = Array.from(run.cardEl.querySelectorAll<HTMLElement>("[data-tool-id]")).find(
      (el) => el.dataset.toolId === part.toolId,
    );
    const nextEl = buildPartElement(part, renderOpts);
    if (existing) {
      existing.replaceWith(nextEl);
    } else {
      run.cardEl.insertBefore(nextEl, run.thinkingEl);
    }
    if (part.state === "running") {
      run.thinkStepEl.textContent = part.summary || part.name;
    }
    return;
  }

  // 直前の作業の行が同じパスの edit なら、カードだけにする（履歴の描き方とそろえる）
  const prev = run.thinkingEl.previousElementSibling as HTMLElement | null;
  if (
    prev?.dataset.partKind === "tool" &&
    isToolSupersededByEdit(
      {
        kind: "tool",
        toolId: prev.dataset.toolId ?? "",
        name: prev.dataset.toolName ?? "",
        summary: prev.dataset.toolSummary ?? "",
        state: (prev.dataset.toolState ?? "running") as ToolState,
      },
      part,
    )
  ) {
    prev.remove();
  }
  run.cardEl.insertBefore(buildPartElement(part, renderOpts), run.thinkingEl);
}

/** 巻き戻しで消える要素（seq が fromSeq 以降の履歴）。ライブカードと履歴の見出し類は含めない */
export function collectElementsFromSeq(threadEl: HTMLElement, fromSeq: number): HTMLElement[] {
  const inner = threadEl.querySelector<HTMLElement>(".thread-inner");
  if (!inner) return [];
  const out: HTMLElement[] = [];
  let removing = false;
  for (const child of Array.from(inner.children)) {
    const el = child as HTMLElement;
    if (
      el.classList.contains("hist-load-more-wrap") ||
      el.classList.contains("hist-no-more") ||
      el.classList.contains("hist-status")
    ) {
      continue;
    }
    if (el.dataset.chatLive === "1" || el.dataset.chatLiveUser === "1") {
      continue;
    }
    const seq = parsePositiveSeq(el.dataset.seq);
    if (seq !== null && seq >= fromSeq) {
      removing = true;
    }
    if (removing) {
      out.push(el);
    }
  }
  return out;
}
