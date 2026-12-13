import { errorMessageKey, extractErrorBody, type Key, setErrorText } from "../core";
import type { ErrorBody, RepoInfo, SessionExistsDetails } from "../protocol.gen";
import { getEl, setText } from "./dom";
import type { ModalHost } from "./modal";
import type { UiClient } from "./types";

/**
 * SCR-009 ワークツリー作成。閉じたあとに届いた古い応答は世代番号で捨てる。
 * 同じブランチのセッションがあれば「既存を開く」を出す。
 */

export interface TreeCreateModal {
  readonly overlay: HTMLElement;
  readonly closeBtn: HTMLElement;
  open(repoId: string, opener?: HTMLElement | null): void;
  /** 閉じた・置き換わったとき。応答待ちの結果を捨てる */
  invalidate(): void;
  applyI18n(): void;
}

export interface TreeCreateModalOptions {
  signal: AbortSignal;
  client: UiClient;
  modals: ModalHost;
  msg: (key: Key) => string;
  /** 切断中はホストへ送らず、そのことを出す。省略時は接続中とみなす */
  isConnected?: () => boolean;
  getRepos: () => ReadonlyArray<RepoInfo>;
  /** 作れたあと（モーダルは閉じてある） */
  onCreated: (repoId: string, branch: string, sessionId: string | null) => Promise<void>;
  /** 「既存を開く」 */
  onOpenExisting: (sessionId: string) => void;
}

function isSessionExistsDetails(d: ErrorBody["details"]): d is SessionExistsDetails {
  return Boolean(d && typeof d === "object" && "sessionId" in d && typeof d.sessionId === "string");
}

export function mountTreeCreateModal(options: TreeCreateModalOptions): TreeCreateModal {
  const { signal, client, modals, msg } = options;

  const overlay = getEl<HTMLElement>("treeCreateModal");
  const closeBtn = getEl<HTMLButtonElement>("closeTreeCreate");
  const form = getEl<HTMLFormElement>("treeCreateForm");
  const branchInput = getEl<HTMLInputElement>("treeBranchInput");
  const baseBranchInput = getEl<HTMLInputElement>("treeBaseBranchInput");
  const errorEl = getEl<HTMLElement>("treeCreateError");
  const openExistingBtn = getEl<HTMLButtonElement>("treeOpenExistingBtn");
  const cancelBtn = getEl<HTMLButtonElement>("treeCreateCancelBtn");
  const submitBtn = getEl<HTMLButtonElement>("treeCreateSubmitBtn");

  let repoId: string | null = null;
  let gen = 0;
  let existingSessionId: string | null = null;

  function clearError(): void {
    existingSessionId = null;
    errorEl.hidden = true;
    errorEl.textContent = "";
    openExistingBtn.hidden = true;
  }

  function isStale(reqGen: number): boolean {
    return reqGen !== gen || modals.active !== overlay;
  }

  branchInput.addEventListener("input", () => clearError(), { signal });

  form.addEventListener(
    "submit",
    async (e: Event) => {
      e.preventDefault();
      if (!repoId) return;
      const reqRepoId = repoId;
      const reqGen = gen;
      const branch = branchInput.value.trim();
      const baseBranch = baseBranchInput.value.trim();
      if (!branch) return;

      clearError();

      if (!client.createWorktree) return;
      if (options.isConnected && !options.isConnected()) {
        errorEl.textContent = msg("error.offline");
        errorEl.hidden = false;
        return;
      }
      submitBtn.disabled = true;

      try {
        const res = await client.createWorktree({ repoId: reqRepoId, branch, baseBranch });
        if (isStale(reqGen)) return;
        modals.close();
        const createdSessionId =
          res && typeof res === "object" && "sessionId" in res && typeof res.sessionId === "string"
            ? res.sessionId
            : null;
        await options.onCreated(reqRepoId, branch, createdSessionId);
      } catch (err) {
        if (isStale(reqGen)) return;
        const body = extractErrorBody(err);
        if (body?.code === "SESSION_EXISTS" && isSessionExistsDetails(body.details)) {
          existingSessionId = body.details.sessionId;
          setErrorText(errorEl, msg("tree.exists"), body.message);
          errorEl.hidden = false;
          openExistingBtn.textContent = msg("tree.openExisting");
          openExistingBtn.hidden = false;
        } else {
          setErrorText(errorEl, msg(errorMessageKey(body?.code)), body?.message);
          errorEl.hidden = false;
        }
      } finally {
        if (!isStale(reqGen)) submitBtn.disabled = false;
      }
    },
    { signal },
  );

  openExistingBtn.addEventListener(
    "click",
    () => {
      const sid = existingSessionId;
      modals.close();
      if (sid) options.onOpenExisting(sid);
    },
    { signal },
  );

  cancelBtn.addEventListener("click", () => modals.close(), { signal });

  return {
    overlay,
    closeBtn,
    open(nextRepoId, opener) {
      gen++;
      repoId = nextRepoId;
      const repo = options.getRepos().find((r) => r.repoId === nextRepoId);
      branchInput.value = "";
      baseBranchInput.value = repo?.defaultBranch ?? "main";
      clearError();
      submitBtn.disabled = false;
      modals.open(overlay, opener);
    },
    invalidate() {
      gen++;
      repoId = null;
      existingSessionId = null;
    },
    applyI18n() {
      setText("treeCreateTitle", msg("tree.createTitle"));
      closeBtn.setAttribute("aria-label", msg("common.close"));
      setText("treeBranchLabel", msg("tree.branch"));
      setText("treeBaseBranchLabel", msg("tree.baseBranch"));
      openExistingBtn.textContent = msg("tree.openExisting");
      cancelBtn.textContent = msg("common.cancel");
      submitBtn.textContent = msg("tree.create");
    },
  };
}
