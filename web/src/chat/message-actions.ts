// 会話の吹き出しに付けるボタン（コピー・編集・再送信）と、編集欄・コピーの結果表示の DOM
import { iconCheck, iconCopy, iconEdit, iconResend, type Key, userContentOf } from "../core";
import { markdownSource } from "../markdown";

const COPY_FEEDBACK_MS = 1_500;

function actionButton(action: string, label: string, icon: SVGElement): HTMLButtonElement {
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "msg-action";
  btn.dataset.action = action;
  btn.title = label;
  btn.setAttribute("aria-label", label);
  btn.appendChild(icon);
  return btn;
}

function setLabel(btn: HTMLButtonElement, label: string): void {
  btn.title = label;
  btn.setAttribute("aria-label", label);
}

function copyFeedbackEl(): HTMLElement {
  const feedback = document.createElement("span");
  feedback.className = "msg-copy-feedback";
  feedback.setAttribute("role", "status");
  feedback.setAttribute("aria-live", "polite");
  feedback.hidden = true;
  return feedback;
}

export interface UserActionLabels {
  copy: string;
  edit: string;
  resend: string;
}

/** 自分の吹き出しにコピー・編集・再送信を付ける（あれば文言と押せるかだけ合わせる） */
export function decorateUserMessage(wrap: HTMLElement, labels: UserActionLabels, canAct: boolean): void {
  let actions = wrap.querySelector<HTMLElement>(".msg-actions");
  let copyBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="copy"]');
  let editBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="edit"]');
  let resendBtn = wrap.querySelector<HTMLButtonElement>('button[data-action="resend"]');

  if (!actions) {
    actions = document.createElement("div");
    actions.className = "msg-actions";
    wrap.appendChild(actions);
  }

  if (!copyBtn) {
    copyBtn = actionButton("copy", labels.copy, iconCopy());
    actions.appendChild(copyBtn);
  } else if (!copyBtn.classList.contains("done")) {
    setLabel(copyBtn, labels.copy);
  }

  if (!editBtn) {
    editBtn = actionButton("edit", labels.edit, iconEdit());
    actions.appendChild(editBtn);
  } else {
    setLabel(editBtn, labels.edit);
  }

  if (!resendBtn) {
    resendBtn = actionButton("resend", labels.resend, iconResend());
    actions.appendChild(resendBtn);
  } else {
    setLabel(resendBtn, labels.resend);
  }

  if (!wrap.querySelector(".msg-copy-feedback")) {
    actions.appendChild(copyFeedbackEl());
  }

  editBtn.disabled = !canAct;
  resendBtn.disabled = !canAct;
}

/** 履歴の AI の返答（本文があるもの）の下にコピーボタンを付ける。実行中のライブカードには付けない */
export function decorateAiMessages(threadEl: HTMLElement, copyLabel: string): void {
  for (const card of Array.from(threadEl.querySelectorAll<HTMLElement>(".msg-ai[data-seq]"))) {
    if (card.dataset.kind !== "chat") continue;
    if (!card.querySelector(':scope > [data-part-kind="text"]')) continue;
    let copyBtn = card.querySelector<HTMLButtonElement>(':scope > .msg-actions > button[data-action="copy"]');
    if (!copyBtn) {
      const actions = document.createElement("div");
      actions.className = "msg-actions";
      copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "msg-action";
      copyBtn.dataset.action = "copy";
      copyBtn.appendChild(iconCopy());
      actions.append(copyBtn, copyFeedbackEl());
      card.appendChild(actions);
    }
    if (!copyBtn.classList.contains("done")) {
      setLabel(copyBtn, copyLabel);
    }
  }
}

/** コピーする文字列。AI の返答は本文だけ（作業の行・ファイルのカードは含めない） */
export function copyTextOf(wrap: HTMLElement | null): string {
  if (!wrap) return "";
  if (wrap.classList.contains("msg-ai")) {
    return Array.from(wrap.querySelectorAll<HTMLElement>(':scope > [data-part-kind="text"]'))
      .map((el) => markdownSource(el))
      .join("\n\n");
  }
  return userContentOf(wrap);
}

export interface EditBox {
  editBox: HTMLElement;
  textareaEl: HTMLTextAreaElement;
  cancelBtn: HTMLButtonElement;
  saveBtn: HTMLButtonElement;
}

/** 自分の吹き出しを置き換える編集欄（文・取り消し・送信） */
export function buildEditBox(seq: number, originalText: string, msg: (key: Key) => string): EditBox {
  const editBox = document.createElement("div");
  editBox.className = "msg-edit";

  const textareaEl = document.createElement("textarea");
  textareaEl.dataset.editSeq = String(seq);
  textareaEl.setAttribute("aria-label", msg("chat.edit"));
  textareaEl.value = originalText;

  const bar = document.createElement("div");
  bar.className = "msg-edit-bar";

  const cancelBtn = document.createElement("button");
  cancelBtn.type = "button";
  cancelBtn.className = "btn btn-ghost";
  cancelBtn.dataset.action = "edit-cancel";
  cancelBtn.textContent = msg("chat.cancel");

  const saveBtn = document.createElement("button");
  saveBtn.type = "button";
  saveBtn.className = "btn btn-primary";
  saveBtn.dataset.action = "edit-save";
  saveBtn.dataset.seq = String(seq);
  saveBtn.textContent = msg("chat.send");

  bar.append(cancelBtn, saveBtn);
  editBox.append(textareaEl, bar);
  return { editBox, textareaEl, cancelBtn, saveBtn };
}

export interface CopyContext {
  msg: (key: Key) => string;
  isPlainHttp: () => boolean;
  isDisposed: () => boolean;
  /** 「コピーしました」を戻すタイマー（破棄のときに止める） */
  timers: Set<ReturnType<typeof setTimeout>>;
}

/** コピーボタンが押された。クリップボードへ書き、しばらく結果を出す */
export async function copyMessage(btn: HTMLButtonElement, ctx: CopyContext): Promise<void> {
  if (btn.disabled || ctx.isPlainHttp()) return;
  const wrap = btn.closest<HTMLElement>(".msg-user-wrap, .msg-ai");
  const text = copyTextOf(wrap);
  const feedback = btn.parentElement?.querySelector<HTMLElement>(".msg-copy-feedback") ?? null;

  try {
    if (!navigator.clipboard?.writeText) {
      throw new Error("Clipboard API unavailable");
    }
    await navigator.clipboard.writeText(text);
    if (ctx.isDisposed()) return;

    const copiedLabel = ctx.msg("chat.copied");
    btn.classList.add("done");
    setLabel(btn, copiedLabel);
    btn.replaceChildren(iconCheck());
    if (feedback) {
      feedback.textContent = copiedLabel;
      feedback.hidden = false;
    }

    const timer = setTimeout(() => {
      ctx.timers.delete(timer);
      if (ctx.isDisposed()) return;
      btn.classList.remove("done");
      btn.replaceChildren(iconCopy());
      if (!ctx.isPlainHttp()) setLabel(btn, ctx.msg("chat.copy"));
      if (feedback) {
        feedback.textContent = "";
        feedback.hidden = true;
      }
    }, COPY_FEEDBACK_MS);
    ctx.timers.add(timer);
  } catch {
    if (ctx.isDisposed()) return;
    const failLabel = ctx.msg("chat.copyFailed");
    btn.title = failLabel;
    if (feedback) {
      feedback.textContent = failLabel;
      feedback.hidden = false;
    }
  }
}
