import { errorMessageKey, extractErrorBody, formatTemplate, type Key, setErrorText } from "../core";
import { getEl } from "./dom";
import type { ModalHost } from "./modal";
import type { DeleteTarget, UiClient } from "./types";

/** SCR-010 削除確認：リポジトリかワークツリーを消す前に名前を見せて確かめる。 */

export interface DeleteConfirmModal {
  readonly overlay: HTMLElement;
  readonly closeBtn: HTMLElement;
  open(target: DeleteTarget, opener?: HTMLElement | null): void;
  applyI18n(): void;
}

export interface DeleteConfirmModalOptions {
  signal: AbortSignal;
  client: UiClient;
  modals: ModalHost;
  msg: (key: Key) => string;
  /** 切断中はホストへ送らず、そのことを出す。省略時は接続中とみなす */
  isConnected?: () => boolean;
  /** 削除に成功したあと。サイドバーの一覧を取り直す */
  onDeleted?: (target: DeleteTarget) => void | Promise<void>;
}

export function mountDeleteConfirmModal(options: DeleteConfirmModalOptions): DeleteConfirmModal {
  const { signal, client, modals, msg } = options;

  const overlay = getEl<HTMLElement>("deleteConfirmModal");
  const closeBtn = getEl<HTMLButtonElement>("closeDeleteConfirm");
  const titleEl = getEl<HTMLElement>("deleteConfirmTitle");
  const targetEl = getEl<HTMLElement>("deleteConfirmTarget");
  const warningEl = getEl<HTMLElement>("deleteConfirmWarning");
  const errorEl = getEl<HTMLElement>("deleteConfirmError");
  const cancelBtn = getEl<HTMLButtonElement>("deleteConfirmCancel");
  const submitBtn = getEl<HTMLButtonElement>("deleteConfirmSubmit");

  let target: DeleteTarget | null = null;

  function renderCopy(): void {
    if (!target) return;
    titleEl.textContent = msg(target.kind === "repo" ? "repo.deleteTitle" : "tree.deleteTitle");
    targetEl.textContent = target.name;
    const warningKey: Key = target.kind === "repo" ? "repo.deleteWarning" : "tree.deleteWarning";
    warningEl.textContent = formatTemplate(msg(warningKey), { name: target.name });
  }

  cancelBtn.addEventListener("click", () => modals.close(), { signal });

  submitBtn.addEventListener(
    "click",
    async () => {
      if (!target) return;
      errorEl.hidden = true;
      errorEl.textContent = "";
      if (options.isConnected && !options.isConnected()) {
        errorEl.textContent = msg("error.offline");
        errorEl.hidden = false;
        return;
      }
      submitBtn.disabled = true;

      try {
        if (target.kind === "repo") {
          await client.deleteRepo?.({ repoId: target.repoId });
        } else {
          await client.deleteWorktree?.({ sessionId: target.sessionId });
        }
        const deleted = target;
        modals.close();
        await options.onDeleted?.(deleted);
      } catch (err) {
        const body = extractErrorBody(err);
        setErrorText(errorEl, msg(errorMessageKey(body?.code)), body?.message);
        errorEl.hidden = false;
      } finally {
        submitBtn.disabled = false;
      }
    },
    { signal },
  );

  return {
    overlay,
    closeBtn,
    open(next, opener) {
      target = next;
      errorEl.hidden = true;
      errorEl.textContent = "";
      submitBtn.disabled = false;
      renderCopy();
      modals.open(overlay, opener);
    },
    applyI18n() {
      closeBtn.setAttribute("aria-label", msg("common.close"));
      cancelBtn.textContent = msg("common.stop");
      submitBtn.textContent = msg("common.delete");
      renderCopy();
    },
  };
}
