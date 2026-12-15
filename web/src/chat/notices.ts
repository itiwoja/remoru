// 入力欄の上の案内（スラッシュコマンドの結果・画像のエラー・中断/失敗・切り捨て）
import { errorMessageKey, type Key, setErrorText } from "../core";
import type { ErrorBody } from "../protocol.gen";
import type { AddImageError } from "./attachments";

export interface RunOutcome {
  status: "aborted" | "failed";
  error: ErrorBody | null;
}

export interface NoticesState {
  /** スラッシュコマンドの結果（次の通常送信かセッション切替まで残す） */
  localNotice: string | null;
  /** 画像を足せなかった理由（次に足せたとき・送信・セッション切替まで残す） */
  attachError: AddImageError | null;
  runOutcome: RunOutcome | null;
  truncated: boolean;
}

function noticeBox(className: string, role: string, dataRole: string): {
  box: HTMLElement;
  textEl: HTMLElement;
} {
  const box = document.createElement("div");
  box.className = className;
  box.setAttribute("role", role);
  box.dataset.role = dataRole;
  const textEl = document.createElement("span");
  textEl.className = "chat-notice-text";
  box.appendChild(textEl);
  return { box, textEl };
}

/** 案内をすべて描き直す。何も無ければ入れ物ごと隠す */
export function renderNotices(el: HTMLElement, state: NoticesState, msg: (key: Key) => string): void {
  const items: HTMLElement[] = [];

  // 0. スラッシュコマンドの結果
  if (state.localNotice !== null) {
    const { box, textEl } = noticeBox("chat-notice", "status", "chat-slash-notice");
    textEl.textContent = state.localNotice;
    items.push(box);
  }

  // 0.5 画像を足せなかった理由
  if (state.attachError !== null) {
    const { box, textEl } = noticeBox("chat-notice err", "alert", "chat-attach-error");
    textEl.textContent = msg(
      state.attachError === "tooMany"
        ? "chat.imageTooMany"
        : state.attachError === "tooLarge"
          ? "chat.imageTooLarge"
          : "chat.imageUnsupported",
    );
    items.push(box);
  }

  // 1. 中断 / 失敗ステータスとエラー表示
  const outcome = state.runOutcome;
  if (outcome) {
    const failed = outcome.status === "failed";
    const { box, textEl } = noticeBox(
      failed ? "chat-notice err" : "chat-notice",
      failed ? "alert" : "status",
      "chat-run-status",
    );
    box.dataset.status = outcome.status;
    if (outcome.status === "aborted") {
      textEl.textContent = msg("chat.statusAborted");
    } else if (outcome.error) {
      const errText = msg(errorMessageKey(outcome.error.code));
      setErrorText(textEl, `${msg("chat.statusFailed")}: ${errText}`, outcome.error.message);
    } else {
      textEl.textContent = msg("chat.statusFailed");
    }
    items.push(box);
  }

  // 4. truncated 切り捨て案内
  if (state.truncated) {
    const { box, textEl } = noticeBox("chat-notice", "note", "chat-truncated");
    textEl.textContent = msg("chat.truncated");
    items.push(box);
  }

  el.replaceChildren(...items);
  el.hidden = items.length === 0;
}
