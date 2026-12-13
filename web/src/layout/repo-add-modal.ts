import { errorMessageKey, extractErrorBody, type Key, setErrorText } from "../core";
import type { CloneFailedDetails, ErrorBody, HarnessKind, RepoCloneProgress, RepoInfo } from "../protocol.gen";
import { getEl, setText } from "./dom";
import type { ModalHost } from "./modal";
import { deriveRepoName, isValidRepoUrl } from "./repo-url";
import type { UiClient } from "./types";

/** SCR-008 リポジトリ登録：URL とハーネスを入れて clone し、進み具合を出す。 */

export interface RepoAddModal {
  readonly overlay: HTMLElement;
  readonly closeBtn: HTMLElement;
  open(opener?: HTMLElement | null): void;
  /** `repo.cloneProgress` を受けたとき */
  handleCloneProgress(progress: RepoCloneProgress): void;
  /** `repo.changed` で一覧が変わったとき（clone の成否を拾う） */
  handleReposChanged(repos: ReadonlyArray<RepoInfo>): void;
  applyI18n(): void;
}

export interface RepoAddModalOptions {
  signal: AbortSignal;
  client: UiClient;
  modals: ModalHost;
  msg: (key: Key) => string;
  /** 切断中はホストへ送らず、そのことを出す。省略時は接続中とみなす */
  isConnected?: () => boolean;
  getRepos: () => ReadonlyArray<RepoInfo>;
}

function isCloneFailedDetails(d: ErrorBody["details"]): d is CloneFailedDetails {
  return Boolean(d && typeof d === "object" && "reason" in d && typeof d.reason === "string");
}

export function mountRepoAddModal(options: RepoAddModalOptions): RepoAddModal {
  const { signal, client, modals, msg } = options;

  const overlay = getEl<HTMLElement>("repoAddModal");
  const closeBtn = getEl<HTMLButtonElement>("closeRepoAdd");
  const form = getEl<HTMLFormElement>("repoAddForm");
  const urlInput = getEl<HTMLInputElement>("repoUrlInput");
  const derivedName = getEl<HTMLElement>("repoDerivedName");
  const harnessSelect = getEl<HTMLSelectElement>("repoHarnessSelect");
  const progressEl = getEl<HTMLElement>("repoAddProgress");
  const errorEl = getEl<HTMLElement>("repoAddError");
  const retryBtn = getEl<HTMLButtonElement>("repoAddRetryBtn");
  const cancelBtn = getEl<HTMLButtonElement>("repoAddCancelBtn");
  const submitBtn = getEl<HTMLButtonElement>("repoAddSubmitBtn");

  let pendingCloneRepoId: string | null = null;

  function closeIfOpen(): void {
    if (modals.active === overlay) modals.close();
  }

  function showCloneFailed(): void {
    pendingCloneRepoId = null;
    progressEl.hidden = true;
    errorEl.textContent = msg("repo.cloneFailed");
    errorEl.hidden = false;
    retryBtn.hidden = false;
    submitBtn.disabled = false;
  }

  function clearError(): void {
    errorEl.hidden = true;
    errorEl.textContent = "";
    retryBtn.hidden = true;
  }

  function reset(): void {
    pendingCloneRepoId = null;
    urlInput.value = "";
    harnessSelect.value = "pi";
    derivedName.hidden = true;
    derivedName.textContent = "";
    progressEl.hidden = true;
    progressEl.textContent = "";
    clearError();
    submitBtn.disabled = false;
  }

  urlInput.addEventListener(
    "input",
    () => {
      const derived = deriveRepoName(urlInput.value);
      derivedName.hidden = !derived;
      derivedName.textContent = derived;
      clearError();
    },
    { signal },
  );

  async function submit(): Promise<void> {
    const url = urlInput.value.trim();
    const harness = harnessSelect.value as HarnessKind;
    clearError();

    if (!isValidRepoUrl(url)) {
      errorEl.textContent = msg("repo.invalidUrl");
      errorEl.hidden = false;
      return;
    }

    const derived = deriveRepoName(url);
    if (options.getRepos().some((r) => r.name.toLowerCase() === derived.toLowerCase())) {
      errorEl.textContent = msg("repo.duplicate");
      errorEl.hidden = false;
      return;
    }

    if (!client.addRepo) return;
    if (options.isConnected && !options.isConnected()) {
      errorEl.textContent = msg("error.offline");
      errorEl.hidden = false;
      return;
    }

    submitBtn.disabled = true;
    progressEl.textContent = msg("repo.progress");
    progressEl.hidden = false;

    try {
      const res = await client.addRepo({ url, harness });
      pendingCloneRepoId = res.repoId;
      if (res.status === "ready") {
        pendingCloneRepoId = null;
        closeIfOpen();
      } else if (res.status === "failed") {
        showCloneFailed();
      }
    } catch (err) {
      pendingCloneRepoId = null;
      progressEl.hidden = true;
      const body = extractErrorBody(err);
      if (body?.code === "CLONE_FAILED") {
        // details.reason は git の失敗理由（ホストが整形した構造化情報）なので補足として本文に添える
        const reason = isCloneFailedDetails(body.details) ? body.details.reason : "";
        setErrorText(
          errorEl,
          reason ? `${msg("repo.cloneFailed")}: ${reason}` : msg("repo.cloneFailed"),
          body.message,
        );
        retryBtn.hidden = false;
      } else if (body?.code === "INVALID_PARAM") {
        setErrorText(errorEl, msg("repo.invalidUrl"), body.message);
      } else {
        // clone まで届かなかった失敗（応答の待ち切れなど）を clone の失敗とは言わない
        setErrorText(errorEl, msg(errorMessageKey(body?.code)), body?.message);
        retryBtn.hidden = false;
      }
      errorEl.hidden = false;
      submitBtn.disabled = false;
    }
  }

  form.addEventListener(
    "submit",
    (e: Event) => {
      e.preventDefault();
      void submit();
    },
    { signal },
  );
  retryBtn.addEventListener("click", () => void submit(), { signal });
  cancelBtn.addEventListener("click", () => modals.close(), { signal });

  const phaseKey: Record<RepoCloneProgress["phase"], Key> = {
    connecting: "repo.progressConnecting",
    receiving: "repo.progressReceiving",
    checkout: "repo.progressCheckout",
    done: "repo.progressDone",
  };

  return {
    overlay,
    closeBtn,
    open(opener) {
      reset();
      modals.open(overlay, opener);
    },
    handleCloneProgress(progress) {
      if (pendingCloneRepoId && progress.repoId !== pendingCloneRepoId) return;
      const label = msg(phaseKey[progress.phase]);
      progressEl.textContent = progress.message ? `${label} (${progress.message})` : label;
      progressEl.hidden = false;
      if (progress.phase === "done" && pendingCloneRepoId === progress.repoId) {
        pendingCloneRepoId = null;
        closeIfOpen();
      }
    },
    handleReposChanged(repos) {
      if (!pendingCloneRepoId) return;
      const target = repos.find((r) => r.repoId === pendingCloneRepoId);
      if (target?.status === "ready") {
        pendingCloneRepoId = null;
        closeIfOpen();
      } else if (target?.status === "failed") {
        showCloneFailed();
      }
    },
    applyI18n() {
      setText("repoAddTitle", msg("repo.addTitle"));
      closeBtn.setAttribute("aria-label", msg("common.close"));
      setText("repoUrlLabel", msg("repo.url"));
      setText("repoHarnessLabel", msg("repo.harness"));
      retryBtn.textContent = msg("repo.retry");
      cancelBtn.textContent = msg("common.cancel");
      submitBtn.textContent = msg("repo.add");
    },
  };
}
