// 一番下を見ている間は、出力が増えるたびに一番下へ付いていく。上へ戻したらやめる
import { iconChevDown } from "../core";

const FOLLOW_THRESHOLD_PX = 40;

export interface ThreadFollower {
  /** 一番下へ移し、以後の出力にも付いていく（描画が済んでから） */
  followFromNow(): void;
  destroy(): void;
}

export function createThreadFollower(options: {
  threadEl: HTMLElement;
  composerEl: HTMLElement;
  signal: AbortSignal;
  jumpLabel: () => string;
}): ThreadFollower {
  const { threadEl, composerEl, signal } = options;
  let disposed = false;
  let followBottom = true;
  let followFrame = 0;

  function scrollToBottom(): void {
    threadEl.scrollTop = threadEl.scrollHeight;
  }

  // スマホで 1 画面より上へ戻っているときだけ出す「最新へ」ボタン（見た目は mobile-content.css。デスクトップでは隠れる）
  const jumpLatestEl = document.createElement("button");
  jumpLatestEl.type = "button";
  jumpLatestEl.className = "jump-latest";
  jumpLatestEl.dataset.role = "chat-jump-latest";
  jumpLatestEl.hidden = true;
  jumpLatestEl.appendChild(iconChevDown());
  (composerEl.parentElement ?? composerEl).appendChild(jumpLatestEl);
  jumpLatestEl.addEventListener(
    "click",
    () => {
      const reduce = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
      threadEl.scrollTo({ top: threadEl.scrollHeight, behavior: reduce ? "auto" : "smooth" });
    },
    { signal },
  );

  function syncJumpLatest(): void {
    const away = threadEl.scrollHeight - threadEl.scrollTop - threadEl.clientHeight;
    const show = away > threadEl.clientHeight;
    if (show) jumpLatestEl.setAttribute("aria-label", options.jumpLabel());
    jumpLatestEl.hidden = !show;
  }

  threadEl.addEventListener(
    "scroll",
    () => {
      followBottom =
        threadEl.scrollHeight - threadEl.scrollTop - threadEl.clientHeight <= FOLLOW_THRESHOLD_PX;
      syncJumpLatest();
    },
    { passive: true, signal },
  );

  function followIfNeeded(): void {
    if (disposed || !followBottom || followFrame) return;
    followFrame = requestAnimationFrame(() => {
      followFrame = 0;
      if (!disposed && followBottom) scrollToBottom();
    });
  }
  const observer = new MutationObserver(followIfNeeded);
  observer.observe(threadEl, { childList: true, subtree: true, characterData: true });
  // 図（img）が読み込まれて高さが変わったときも付いていく
  threadEl.addEventListener("load", followIfNeeded, { capture: true, signal });

  return {
    followFromNow() {
      followBottom = true;
      requestAnimationFrame(scrollToBottom);
    },
    destroy() {
      disposed = true;
      observer.disconnect();
      if (followFrame) cancelAnimationFrame(followFrame);
      jumpLatestEl.remove();
    },
  };
}
