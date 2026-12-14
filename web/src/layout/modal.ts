/**
 * モーダルの共通管理：同時に開くのは 1 つ。閉じたら開いたボタンへフォーカスを戻す。
 * 開いたボタンが描き直しで消えていたら、同じ役割のボタン → そのリポジトリの見出し →
 * 「リポジトリを追加」→ レールの順に代わりを探す。
 */

export interface ModalHost {
  /** 今開いているモーダル（なければ null） */
  readonly active: HTMLElement | null;
  open(overlay: HTMLElement, opener?: HTMLElement | null): void;
  close(): void;
  /** 閉じるボタンと、外側を押したら閉じるオーバーレイを結ぶ */
  bindOverlays(modals: ReadonlyArray<{ overlay: HTMLElement; closeBtn: HTMLElement }>): void;
}

export interface ModalHostOptions {
  signal: AbortSignal;
  /** サイドバー（開いたボタンの代わりを探す範囲） */
  projectsEl: HTMLElement;
  addProjectBtn: HTMLElement;
  railChat: HTMLElement;
  /** モーダルが閉じたとき、または別のモーダルに置き換わったとき */
  onDismiss?: (overlay: HTMLElement) => void;
  /** 開いているモーダルが変わったとき */
  onChange?: () => void;
}

interface OpenerDescriptor {
  id?: string;
  addTreeRepoId?: string;
  issuesRepoId?: string;
  deleteRepoId?: string;
  deleteWorktreeSessionId?: string;
  toggleRepoId?: string;
  worktreeRepoId?: string;
  worktreeBranch?: string;
  fallbackRepoId?: string;
}

function isVisibleInModal(el: HTMLElement): boolean {
  return !el.closest("[hidden]");
}

function focusFirstInModal(overlay: HTMLElement): void {
  const firstInput = Array.from(
    overlay.querySelectorAll<HTMLElement>(
      'input:not([disabled]):not([type="hidden"]), textarea:not([disabled]), select:not([disabled])',
    ),
  ).find(isVisibleInModal);
  if (firstInput) {
    firstInput.focus();
    return;
  }
  const firstBtn = Array.from(
    overlay.querySelectorAll<HTMLElement>(
      '.modal-body button:not([disabled]):not([hidden]), .settings-nav button[aria-selected="true"], .modal button:not([disabled])',
    ),
  ).find(isVisibleInModal);
  firstBtn?.focus();
}

function captureOpenerDescriptor(el: HTMLElement | null): OpenerDescriptor | null {
  if (!el) return null;
  const fallbackRepoId = el
    .closest(".tree-group")
    ?.querySelector<HTMLButtonElement>("[data-toggle]")
    ?.dataset.toggle;
  if (el.id) return { id: el.id };
  if (el.dataset.issues) return { issuesRepoId: el.dataset.issues, fallbackRepoId: el.dataset.issues };
  if (el.dataset.addTree) return { addTreeRepoId: el.dataset.addTree, fallbackRepoId: el.dataset.addTree };
  if (el.dataset.deleteRepo) return { deleteRepoId: el.dataset.deleteRepo, fallbackRepoId: el.dataset.deleteRepo };
  if (el.dataset.deleteWorktree) {
    return { deleteWorktreeSessionId: el.dataset.deleteWorktree, fallbackRepoId };
  }
  if (el.dataset.toggle) return { toggleRepoId: el.dataset.toggle, fallbackRepoId: el.dataset.toggle };
  if (el.dataset.repo && el.dataset.branch) {
    return {
      worktreeRepoId: el.dataset.repo,
      worktreeBranch: el.dataset.branch,
      fallbackRepoId: el.dataset.repo,
    };
  }
  return fallbackRepoId ? { fallbackRepoId } : null;
}

function isFocusableElement(el: HTMLElement | null): el is HTMLElement {
  if (!el || !el.isConnected) return false;
  if ("disabled" in el && (el as HTMLButtonElement).disabled) return false;
  return true;
}

export function createModalHost(options: ModalHostOptions): ModalHost {
  const { signal, projectsEl, addProjectBtn, railChat } = options;
  let activeModal: HTMLElement | null = null;
  let modalOpener: HTMLElement | null = null;
  let modalOpenerDesc: OpenerDescriptor | null = null;

  function findInProjects(selector: string, match: (b: HTMLElement) => boolean): HTMLElement | null {
    return Array.from(projectsEl.querySelectorAll<HTMLElement>(selector)).find(match) ?? null;
  }

  function resolveOpenerFocusTarget(
    prev: HTMLElement | null,
    desc: OpenerDescriptor | null,
  ): HTMLElement | null {
    if (isFocusableElement(prev)) return prev;

    if (desc) {
      let matched: HTMLElement | null = null;
      if (desc.id) {
        matched = document.getElementById(desc.id);
      } else if (desc.addTreeRepoId) {
        matched = findInProjects("[data-add-tree]", (b) => b.dataset.addTree === desc.addTreeRepoId);
      } else if (desc.issuesRepoId) {
        matched = findInProjects("[data-issues]", (b) => b.dataset.issues === desc.issuesRepoId);
      } else if (desc.deleteRepoId) {
        matched = findInProjects("[data-delete-repo]", (b) => b.dataset.deleteRepo === desc.deleteRepoId);
      } else if (desc.deleteWorktreeSessionId) {
        matched = findInProjects(
          "[data-delete-worktree]",
          (b) => b.dataset.deleteWorktree === desc.deleteWorktreeSessionId,
        );
      } else if (desc.toggleRepoId) {
        matched = findInProjects("[data-toggle]", (b) => b.dataset.toggle === desc.toggleRepoId);
      } else if (desc.worktreeRepoId && desc.worktreeBranch) {
        matched = findInProjects(
          ".worktree",
          (b) => b.dataset.repo === desc.worktreeRepoId && b.dataset.branch === desc.worktreeBranch,
        );
      }
      if (isFocusableElement(matched)) return matched;

      if (desc.fallbackRepoId) {
        const repoToggle = findInProjects("[data-toggle]", (b) => b.dataset.toggle === desc.fallbackRepoId);
        if (isFocusableElement(repoToggle)) return repoToggle;
      }
    }

    if (prev || desc) {
      if (!document.body.classList.contains("nav-collapsed") && isFocusableElement(addProjectBtn)) {
        return addProjectBtn;
      }
      if (isFocusableElement(railChat)) return railChat;
    }

    return null;
  }

  function open(overlay: HTMLElement, opener?: HTMLElement | null): void {
    if (activeModal && activeModal !== overlay) {
      options.onDismiss?.(activeModal);
      activeModal.classList.remove("open");
    }
    if (!activeModal) {
      modalOpener =
        opener !== undefined
          ? opener
          : document.activeElement instanceof HTMLElement
            ? document.activeElement
            : null;
      modalOpenerDesc = captureOpenerDescriptor(modalOpener);
    }
    activeModal = overlay;
    overlay.classList.add("open");
    options.onChange?.();
    focusFirstInModal(overlay);
  }

  function close(): void {
    if (!activeModal) return;
    const closing = activeModal;
    closing.classList.remove("open");
    activeModal = null;
    options.onDismiss?.(closing);
    options.onChange?.();
    const prev = modalOpener;
    const desc = modalOpenerDesc;
    modalOpener = null;
    modalOpenerDesc = null;
    resolveOpenerFocusTarget(prev, desc)?.focus();
  }

  function bindOverlays(modals: ReadonlyArray<{ overlay: HTMLElement; closeBtn: HTMLElement }>): void {
    for (const { overlay, closeBtn } of modals) {
      closeBtn.addEventListener("click", () => close(), { signal });
      overlay.addEventListener(
        "click",
        (e: MouseEvent) => {
          if (e.target === overlay) close();
        },
        { signal },
      );
    }
  }

  return {
    get active() {
      return activeModal;
    },
    open,
    close,
    bindOverlays,
  };
}
