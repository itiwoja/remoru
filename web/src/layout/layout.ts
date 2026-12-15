import {
  buildMessageElement,
  formatTemplate,
  iconBranch,
  iconChev,
  iconFile,
  iconFolder,
  iconIssueBoard,
  iconPlus,
  iconRepo,
  iconTrash,
  type Key,
  isSessionRunning,
  onRunningSessionsChange,
  t,
} from "../core";
import type {
  AiCommand,
  FileEntry,
  FileReadResponse,
  HistMessage,
  RepoCloneProgress,
  RepoInfo,
  WorktreeInfo,
} from "../protocol.gen";
import { mountDeleteConfirmModal } from "./delete-confirm-modal";
import { getEl, glide, setText, setTitle } from "./dom";
import { mountIssuesPage } from "./issues-page";
import { type BackGuard, createBackGuard, isMobileLayout, mountDrawerSwipe, onMobileLayoutChange } from "./mobile";
import { createModalHost } from "./modal";
import { mountRepoAddModal } from "./repo-add-modal";
import { CLOSE_GAP, DEFAULT_FILES_W, DEFAULT_SIDEBAR_W, loadSettings, MAIN_MIN, saveSettings } from "./settings";
import { mountSettingsModal } from "./settings-modal";
import { handleSlashCommand, listSlashSuggestions } from "./slash-commands";
import { mountTreeCreateModal } from "./tree-create-modal";
import type { DeleteTarget, UiClient, UiController, UiOptions, UiSettings } from "./types";

/**
 * 3 ペインの画面（SCR-003 サイドバー・スレッド・ファイル）の骨組み。
 * モーダルは各 `*-modal.ts`、設定の保存は `settings.ts`、入力欄の `/` コマンドは `slash-commands.ts` が持つ。
 */

/** 右のファイルペインと右端のレールを出さない（docs/design/02_ui.md SCR-001）。戻すときは false にする */
export const FILES_PANE_HIDDEN = true;

export function initUi(options: UiOptions = {}): UiController {
  const client: UiClient = options.client ?? {};
  const manageThread = options.manageThread ?? true;
  const manageFiles = options.manageFiles ?? true;
  const ac = new AbortController();
  const { signal } = ac;

  const settings: UiSettings = loadSettings();

  // アプリケーション状態
  let connected = false;
  let hostLabel = "";
  let repos: RepoInfo[] = [];
  const worktreesByRepo = new Map<string, WorktreeInfo[]>();
  const openRepos = new Set<string>();
  let activeSelection: { repoId: string; branch: string; sessionId: string | null } | null = null;
  let selectionSeq = 0;
  let fileReadSeq = 0;
  const repoTreeLoadSeq = new Map<string, number>();

  let currentMessages: HistMessage[] | null = null;
  let currentFileEntries: FileEntry[] = [];
  let currentFileDir = "";
  let currentOpenFile: FileReadResponse | null = null;
  let loadingThread = false;

  // DOM 参照
  const railChat = getEl<HTMLButtonElement>("railChat");
  const railFiles = getEl<HTMLButtonElement>("railFiles");
  const railIssues = getEl<HTMLButtonElement>("railIssues");
  const railSettings = getEl<HTMLButtonElement>("railSettings");
  const sidebarEl = getEl<HTMLElement>("sidebar");
  const addProjectBtn = getEl<HTMLButtonElement>("addProject");
  const projectsEl = getEl<HTMLElement>("projects");
  const connEl = getEl<HTMLElement>("conn");
  const connTextEl = getEl<HTMLElement>("connText");
  const sidebarResizer = getEl<HTMLElement>("sidebarResizer");
  const threadEl = getEl<HTMLElement>("thread");
  const composerEl = getEl<HTMLElement>("composer");
  const inputEl = getEl<HTMLTextAreaElement>("input");
  const shellWhereEl = getEl<HTMLElement>("shellWhere");
  const effortEl = getEl<HTMLElement>("effort");
  const sendBtn = getEl<HTMLButtonElement>("send");
  const filesEl = getEl<HTMLElement>("files");
  const filesWhereEl = getEl<HTMLElement>("filesWhere");
  const filesBodyEl = getEl<HTMLElement>("filesBody");
  const filesResizer = getEl<HTMLElement>("filesResizer");
  const topbarMenu = getEl<HTMLButtonElement>("topbarMenu");
  const topbarTitle = getEl<HTMLButtonElement>("topbarTitle");
  const topbarConn = getEl<HTMLElement>("topbarConn");
  const topbarBranch = getEl<HTMLElement>("topbarBranch");
  const topbarRepo = getEl<HTMLElement>("topbarRepo");
  const topbarIssues = getEl<HTMLButtonElement>("topbarIssues");
  const sidebarSettings = getEl<HTMLButtonElement>("sidebarSettings");
  const topbarFiles = getEl<HTMLButtonElement>("topbarFiles");
  const drawerBackdrop = getEl<HTMLElement>("drawerBackdrop");

  const worktreeHl = document.createElement("span");
  worktreeHl.className = "glide-hl wt-hl";
  worktreeHl.setAttribute("aria-hidden", "true");

  const msg = (key: Key): string => t(settings.lang, key);

  // ---------- 3ペイン開閉・リサイズ ----------
  interface PanelSpec {
    el: HTMLElement;
    handle: HTMLElement;
    varName: "--sidebar-w" | "--files-w";
    def: number;
    min: number;
    max: number;
    side: "left" | "right";
    width: number;
    isOpen: () => boolean;
    setOpen: (on: boolean) => void;
    saveWidth: (w: number) => void;
  }

  // スマホの「戻る」でドロワーなどを閉じる（下で作る。作る前の syncRail では何もしない）
  let backGuard: BackGuard | null = null;

  function syncRail(): void {
    // スマホではサイドバーはドロワー。開閉は保存する設定（nav-collapsed）とは別に持つ
    const chatOn = isMobileLayout()
      ? document.body.classList.contains("drawer-open")
      : !document.body.classList.contains("nav-collapsed");
    const filesOn = document.body.classList.contains("files-open");
    railChat.setAttribute("aria-pressed", String(chatOn));
    railChat.title = msg(chatOn ? "pane.closeSidebar" : "pane.openSidebar");
    railChat.setAttribute("aria-label", railChat.title);
    railFiles.setAttribute("aria-pressed", String(filesOn));
    railFiles.title = msg(filesOn ? "pane.closeFiles" : "pane.openFiles");
    railFiles.setAttribute("aria-label", railFiles.title);
    railSettings.title = msg("rail.settings");
    // syncRail は Issue のページを組み立てる前にも呼ばれる
    const issuesOn = document.body.classList.contains("issues-open");
    railIssues.setAttribute("aria-pressed", String(issuesOn));
    railIssues.title = msg(issuesOn ? "issue.closePage" : "issue.openPage");
    railIssues.setAttribute("aria-label", railIssues.title);
    railSettings.setAttribute("aria-label", railSettings.title);
    sidebarSettings.title = railSettings.title;
    sidebarSettings.setAttribute("aria-label", railSettings.title);
    syncTopbar(chatOn, filesOn, issuesOn);
    backGuard?.sync();
  }

  /** 上のバー（スマホの縦向き）：メニュー・ファイルのボタンと、いま開いているものの名前 */
  function syncTopbar(drawerOn: boolean, filesOn: boolean, issuesOn: boolean): void {
    const menuLabel = msg(drawerOn ? "mobile.closeMenu" : "mobile.openMenu");
    topbarMenu.setAttribute("aria-label", menuLabel);
    topbarMenu.title = menuLabel;
    topbarMenu.setAttribute("aria-expanded", String(drawerOn));
    const filesLabel = msg(filesOn ? "mobile.closeFiles" : "mobile.openFiles");
    topbarFiles.setAttribute("aria-label", filesLabel);
    topbarFiles.title = filesLabel;
    topbarFiles.setAttribute("aria-pressed", String(filesOn));
    const issuesLabel = msg(issuesOn ? "issue.closePage" : "issue.openPage");
    topbarIssues.setAttribute("aria-label", issuesLabel);
    topbarIssues.title = issuesLabel;
    topbarIssues.setAttribute("aria-pressed", String(issuesOn));
    // 1 行目：ブランチ（Issue のページ・未選択のときはその名前）、2 行目：リポジトリ名
    let branch = msg("app.name");
    let repoName = "";
    if (issuesOn) {
      branch = msg("issue.pageTitle");
    } else if (activeSelection) {
      branch = activeSelection.branch;
      repoName = repos.find((r) => r.repoId === activeSelection?.repoId)?.name ?? "";
    }
    topbarBranch.textContent = branch;
    topbarRepo.textContent = repoName;
    topbarRepo.hidden = repoName === "";
    topbarTitle.setAttribute("aria-label", repoName ? `${branch} (${repoName})` : branch);
  }

  /** スマホのドロワー（サイドバー）を開閉する。保存はしない */
  function setDrawerOpen(open: boolean): void {
    const nextOpen = open && isMobileLayout();
    const wasOpen = document.body.classList.contains("drawer-open");
    document.body.classList.toggle("drawer-open", nextOpen);
    syncRail();
    if (nextOpen && !wasOpen) {
      refreshOpenWorktrees();
    }
  }

  function setSidebarCollapsed(collapsed: boolean): void {
    if (isMobileLayout()) {
      setDrawerOpen(!collapsed);
      return;
    }
    const wasCollapsed = settings.sidebarCollapsed;
    settings.sidebarCollapsed = collapsed;
    document.body.classList.toggle("nav-collapsed", collapsed);
    saveSettings(settings);
    syncRail();
    if (!collapsed && wasCollapsed) {
      refreshOpenWorktrees();
    }
  }

  function setFilesOpen(open: boolean): void {
    if (FILES_PANE_HIDDEN) open = false;
    if (open && isMobileLayout()) document.body.classList.remove("drawer-open");
    settings.filesOpen = open;
    document.body.classList.toggle("files-open", open);
    saveSettings(settings);
    syncRail();
  }

  const panels: Record<"sidebar" | "files", PanelSpec> = {
    sidebar: {
      el: sidebarEl,
      handle: sidebarResizer,
      varName: "--sidebar-w",
      def: DEFAULT_SIDEBAR_W,
      min: 200,
      max: 480,
      side: "left",
      width: settings.sidebarWidth,
      isOpen: () => !document.body.classList.contains("nav-collapsed"),
      setOpen: (on) => setSidebarCollapsed(!on),
      saveWidth: (w) => {
        settings.sidebarWidth = w;
        saveSettings(settings);
      },
    },
    files: {
      el: filesEl,
      handle: filesResizer,
      varName: "--files-w",
      def: DEFAULT_FILES_W,
      min: 280,
      max: 900,
      side: "right",
      width: settings.filePaneWidth,
      isOpen: () => document.body.classList.contains("files-open"),
      setOpen: (on) => setFilesOpen(on),
      saveWidth: (w) => {
        settings.filePaneWidth = w;
        saveSettings(settings);
      },
    },
  };

  function otherWidth(name: "sidebar" | "files"): number {
    const other = panels[name === "sidebar" ? "files" : "sidebar"];
    return other.isOpen() ? other.el.offsetWidth : 0;
  }

  // 左右レール（各 64px）は常に画面に残るぶん、パネルの幅の上限から引く
  const RAILS_W = 128;
  function maxWidth(name: "sidebar" | "files"): number {
    const pn = panels[name];
    return Math.max(pn.min, Math.min(pn.max, window.innerWidth - otherWidth(name) - MAIN_MIN - RAILS_W));
  }

  function clampWidth(name: "sidebar" | "files", w: number): number {
    const pn = panels[name];
    return Math.round(Math.min(maxWidth(name), Math.max(pn.min, w)));
  }

  function setWidth(name: "sidebar" | "files", w: number, remember = true): void {
    const pn = panels[name];
    pn.width = clampWidth(name, w);
    document.documentElement.style.setProperty(pn.varName, `${pn.width}px`);
    pn.handle.setAttribute("aria-valuenow", String(pn.width));
    if (remember) pn.saveWidth(pn.width);
  }

  for (const [name, pn] of Object.entries(panels) as Array<["sidebar" | "files", PanelSpec]>) {
    pn.handle.setAttribute("aria-valuemin", String(pn.min));
    pn.handle.setAttribute("aria-valuemax", String(pn.max));
    setWidth(name, pn.width, false);

    pn.handle.addEventListener(
      "pointerdown",
      (e: PointerEvent) => {
        if (e.button !== 0) return;
        e.preventDefault();
        pn.handle.setPointerCapture?.(e.pointerId);
        pn.handle.classList.add("dragging");
        document.body.classList.add("resizing");

        const rect = pn.el.getBoundingClientRect();
        const edge = pn.side === "left" ? rect.left : rect.right;
        const startWidth = pn.width;
        let finished = false;

        const move = (ev: PointerEvent) => {
          const w = pn.side === "left" ? ev.clientX - edge : edge - ev.clientX;
          if (w < pn.min - CLOSE_GAP) {
            if (pn.isOpen()) {
              pn.setOpen(false);
              setWidth(name, startWidth, false);
            }
            return;
          }
          if (!pn.isOpen()) pn.setOpen(true);
          setWidth(name, w, false);
        };

        const up = () => {
          if (finished) return;
          finished = true;
          pn.handle.removeEventListener("pointermove", move);
          pn.handle.removeEventListener("pointerup", up);
          pn.handle.removeEventListener("pointercancel", up);
          window.removeEventListener("pointermove", move);
          window.removeEventListener("pointerup", up);
          window.removeEventListener("pointercancel", up);
          pn.handle.classList.remove("dragging");
          document.body.classList.remove("resizing");
          pn.saveWidth(pn.width);
          if (!pn.isOpen()) {
            (pn.side === "left" ? railChat : railFiles).focus();
          }
        };

        pn.handle.addEventListener("pointermove", move);
        pn.handle.addEventListener("pointerup", up);
        pn.handle.addEventListener("pointercancel", up);
        window.addEventListener("pointermove", move);
        window.addEventListener("pointerup", up);
        window.addEventListener("pointercancel", up);
      },
      { signal },
    );

    pn.handle.addEventListener(
      "dblclick",
      () => {
        setWidth(name, pn.def, true);
      },
      { signal },
    );

    pn.handle.addEventListener(
      "keydown",
      (e: KeyboardEvent) => {
        const grow = pn.side === "left" ? "ArrowRight" : "ArrowLeft";
        const shrink = pn.side === "left" ? "ArrowLeft" : "ArrowRight";
        if (e.key === grow) {
          setWidth(name, pn.width + 16, true);
        } else if (e.key === shrink) {
          setWidth(name, pn.width - 16, true);
        } else if (e.key === "Enter") {
          setWidth(name, pn.def, true);
        } else {
          return;
        }
        e.preventDefault();
      },
      { signal },
    );
  }

  window.addEventListener(
    "resize",
    () => {
      // スマホのレイアウトはパネルの幅を CSS で決める。ここで幅を触らない
      if (isMobileLayout()) return;
      for (const name of ["files", "sidebar"] as const) {
        const pn = panels[name];
        if (pn.isOpen() && pn.width > maxWidth(name)) {
          setWidth(name, pn.width, false);
        }
      }
    },
    { signal },
  );

  // ---------- 設定の適用 ----------
  // 送信は Enter のみ。Shift / Ctrl / Cmd を伴う Enter は改行
  function shouldSend(e: KeyboardEvent): boolean {
    if (e.key !== "Enter" || e.isComposing) return false;
    return !e.shiftKey && !e.ctrlKey && !e.metaKey;
  }

  function renderConn(): void {
    connEl.classList.toggle("off", !connected);
    connTextEl.textContent = msg(connected ? "conn.connected" : "conn.offline");
    connEl.title = hostLabel;
    // 上のバーの点も #conn と同じ状態にする
    topbarConn.classList.toggle("off", !connected);
    topbarConn.setAttribute("aria-label", connTextEl.textContent ?? "");
  }

  function applyI18n(): void {
    document.documentElement.lang = settings.lang;
    setText("brandName", msg("app.name"));
    setText("projectsLabel", msg("sidebar.projects"));
    setTitle("addProject", msg("sidebar.addProject"));
    addProjectBtn.setAttribute("aria-label", msg("sidebar.addProject"));
    setTitle("sidebarResizer", msg("pane.resizeHint"));
    setTitle("filesResizer", msg("pane.resizeHint"));

    inputEl.placeholder = msg("chat.placeholder");
    setText("shellBadgeLabel", msg("shell.mode"));
    setTitle("attachBtn", msg("chat.attach"));
    if (sendBtn.dataset.action !== "chat-abort" && sendBtn.dataset.action !== "shell-abort") {
      setTitle("send", msg("chat.send"));
      sendBtn.setAttribute("aria-label", msg("chat.send"));
    }

    setText("filesTitle", msg("files.title"));

    settingsModal.applyI18n();
    repoAddModal.applyI18n();
    treeCreateModal.applyI18n();
    deleteConfirmModal.applyI18n();
    issuesPage.applyI18n();

    syncRail();
    settingsModal.applyTheme();
    renderConn();
    renderProjects();
    if (manageThread) {
      if (loadingThread) {
        renderThreadLoading();
      } else if (currentMessages !== null) {
        renderThreadMessages(currentMessages);
      } else {
        renderEmptyThread();
      }
    }
    if (manageFiles) {
      if (currentOpenFile) {
        renderFileContent(currentOpenFile);
      } else if (currentFileEntries.length > 0) {
        renderFileList(currentFileEntries, currentFileDir);
      } else {
        filesBodyEl.replaceChildren();
      }
    }
  }

  // ---------- モーダル（SCR-008・009・010・014）とスラッシュコマンド ----------
  const modals = createModalHost({
    signal,
    projectsEl,
    addProjectBtn,
    railChat,
    onDismiss: (overlay) => {
      if (overlay === treeCreateModal.overlay) treeCreateModal.invalidate();
    },
    onChange: () => {
      settingsModal.syncVisibility();
      backGuard?.sync();
    },
  });
  const closeModal = (): void => modals.close();

  // ハーネス側のスラッシュコマンド（セッションごとに差し替わる）
  let harnessSlashCommands: ReadonlyArray<AiCommand> = [];
  const slashCommand = (text: string): string | null =>
    handleSlashCommand(text, { harnessCommands: harnessSlashCommands, msg });
  const slashSuggestions = (text: string) =>
    listSlashSuggestions(text, { harnessCommands: harnessSlashCommands, msg });
  const isConnected = (): boolean => connected;
  const settingsModal = mountSettingsModal({
    signal,
    modals,
    client,
    msg,
    settings,
    isConnected,
    applyAllI18n: () => applyI18n(),
    onLangChange: options.onLangChange,
    onForgetToken: options.onForgetToken,
    getHarnesses: options.getHarnesses,
    onProvidersChanged: options.onProvidersChanged,
  });
  const repoAddModal = mountRepoAddModal({ signal, client, modals, msg, isConnected, getRepos: () => repos });
  const treeCreateModal = mountTreeCreateModal({
    signal,
    client,
    modals,
    msg,
    isConnected,
    getRepos: () => repos,
    onCreated: async (repoId, branch, sessionId) => {
      const selBefore = selectionSeq;
      openRepos.add(repoId);
      if (client.listWorktrees) {
        await refreshWorktrees(repoId);
      } else {
        renderProjects();
      }
      if (sessionId && selBefore === selectionSeq) {
        await selectWorktree(repoId, branch, sessionId);
      }
    },
    onOpenExisting: (sessionId) => void openSession(sessionId),
  });
  const deleteConfirmModal = mountDeleteConfirmModal({
    signal,
    client,
    modals,
    msg,
    isConnected,
    onDeleted: async (deleted) => {
      clearSelectionIfDeleted(deleted);
      if (deleted.kind === "repo") {
        worktreesByRepo.delete(deleted.repoId);
        openRepos.delete(deleted.repoId);
        if (client.listRepos) {
          repos = await client.listRepos();
        } else {
          repos = repos.filter((r) => r.repoId !== deleted.repoId);
        }
        renderProjects();
        return;
      }
      if (!client.listWorktrees) return;
      const owners = [...worktreesByRepo.entries()]
        .filter(([, list]) => list.some((w) => w.sessionId === deleted.sessionId))
        .map(([repoId]) => repoId);
      const targets = owners.length > 0 ? owners : [...worktreesByRepo.keys()];
      await Promise.all(
        targets.map(async (repoId) => {
          worktreesByRepo.set(repoId, await client.listWorktrees!(repoId));
        }),
      );
      renderProjects();
    },
  });
  modals.bindOverlays([settingsModal, repoAddModal, treeCreateModal, deleteConfirmModal]);

  // ---------- SCR-018 Issue のページ ----------
  const issuesPage = mountIssuesPage({
    signal,
    client,
    msg,
    getLang: () => settings.lang,
    isConnected,
    onToggle: () => syncRail(),
  });
  railIssues.hidden = !client.listIssues;

  const openSettingsModal = (opener?: HTMLElement | null, tab?: "general" | "providers" | "usage"): void =>
    settingsModal.open(opener, tab);

  const openRepoAddModal = (opener?: HTMLElement | null): void => repoAddModal.open(opener);
  const openTreeCreateModal = (repoId: string, opener?: HTMLElement | null): void =>
    treeCreateModal.open(repoId, opener);
  const openDeleteConfirmModal = (target: DeleteTarget, opener?: HTMLElement | null): void =>
    deleteConfirmModal.open(target, opener);
  const openIssuesPage = (repoId?: string | null): void => issuesPage.open(repoId);

  function handleCloneProgress(progress: RepoCloneProgress): void {
    repoAddModal.handleCloneProgress(progress);
  }

  async function refreshWorktrees(repoId: string): Promise<void> {
    if (!client.listWorktrees) return;
    const seq = (repoTreeLoadSeq.get(repoId) ?? 0) + 1;
    repoTreeLoadSeq.set(repoId, seq);
    try {
      const list = await client.listWorktrees(repoId);
      if (repoTreeLoadSeq.get(repoId) !== seq) return;
      worktreesByRepo.set(repoId, list);
      renderProjects();
    } catch {
      // 切断・タイムアウト時は既存の表示を壊さない
    }
  }

  function refreshOpenWorktrees(): void {
    if (!connected || !client.listWorktrees) return;
    for (const repoId of openRepos) {
      const repo = repos.find((r) => r.repoId === repoId);
      if (repo && repo.status === "ready") {
        void refreshWorktrees(repoId);
      }
    }
  }

  function handleRepoChanged(nextRepos: RepoInfo[]): void {
    repos = nextRepos.slice();
    repoAddModal.handleReposChanged(repos);
    issuesPage.setRepos(repos);
    renderProjects();
    refreshOpenWorktrees();
  }

  // ---------- SCR-003 サイドバー描画 ----------
  function renderProjects(): void {
    projectsEl.replaceChildren();

    for (const repo of repos) {
      const isOpen = openRepos.has(repo.repoId);
      const group = document.createElement("div");
      group.className = isOpen ? "tree-group open" : "tree-group";

      const row = document.createElement("div");
      row.className = "project-row";

      const projBtn = document.createElement("button");
      projBtn.type = "button";
      projBtn.className = "project";
      projBtn.dataset.toggle = repo.repoId;
      projBtn.setAttribute("aria-expanded", String(isOpen));
      projBtn.appendChild(iconChev());

      const iconWrap = document.createElement("span");
      iconWrap.className = "project-icon";
      iconWrap.appendChild(iconRepo());
      projBtn.appendChild(iconWrap);

      const meta = document.createElement("span");
      meta.className = "project-meta";
      const nameEl = document.createElement("div");
      nameEl.className = "project-name";
      nameEl.textContent = repo.name;
      meta.appendChild(nameEl);

      if (repo.status === "cloning") {
        const statusEl = document.createElement("div");
        statusEl.className = "project-status";
        statusEl.textContent = msg("repo.cloning");
        meta.appendChild(statusEl);
      } else if (repo.status === "failed") {
        const statusEl = document.createElement("div");
        statusEl.className = "project-status failed";
        statusEl.textContent = msg("repo.cloneFailed");
        meta.appendChild(statusEl);
      }
      projBtn.appendChild(meta);
      row.appendChild(projBtn);

      const actions = document.createElement("div");
      actions.className = "project-actions";

      if (repo.status === "ready" && client.listIssues) {
        const issuesBtn = document.createElement("button");
        issuesBtn.type = "button";
        issuesBtn.className = "row-action-btn";
        issuesBtn.dataset.issues = repo.repoId;
        issuesBtn.title = msg("issue.view");
        issuesBtn.setAttribute("aria-label", msg("issue.view"));
        issuesBtn.appendChild(iconIssueBoard());
        actions.appendChild(issuesBtn);
      }

      if (repo.status === "ready") {
        const addTreeBtn = document.createElement("button");
        addTreeBtn.type = "button";
        addTreeBtn.className = "row-action-btn";
        addTreeBtn.dataset.addTree = repo.repoId;
        addTreeBtn.title = msg("tree.createTitle");
        addTreeBtn.setAttribute("aria-label", msg("tree.createTitle"));
        addTreeBtn.appendChild(iconPlus());
        actions.appendChild(addTreeBtn);
      }

      const delRepoBtn = document.createElement("button");
      delRepoBtn.type = "button";
      delRepoBtn.className = "row-action-btn";
      delRepoBtn.dataset.deleteRepo = repo.repoId;
      delRepoBtn.title = msg("repo.deleteTitle");
      delRepoBtn.setAttribute("aria-label", msg("repo.deleteTitle"));
      delRepoBtn.disabled = repo.status === "cloning";
      delRepoBtn.appendChild(iconTrash());
      actions.appendChild(delRepoBtn);

      row.appendChild(actions);
      group.appendChild(row);

      const wtBox = document.createElement("div");
      wtBox.className = "worktrees";
      const wts = worktreesByRepo.get(repo.repoId) ?? [];

      for (const wt of wts) {
        const wtRow = document.createElement("div");
        wtRow.className = "worktree-row";

        const isActive =
          activeSelection !== null &&
          activeSelection.repoId === repo.repoId &&
          activeSelection.branch === wt.branch;

        const wtBtn = document.createElement("button");
        wtBtn.type = "button";
        wtBtn.className = isActive ? "worktree active" : "worktree";
        if (isSessionRunning(wt.sessionId)) wtBtn.classList.add("running");
        wtBtn.dataset.repo = repo.repoId;
        wtBtn.dataset.branch = wt.branch;
        if (wt.sessionId) {
          wtBtn.dataset.session = wt.sessionId;
        }

        const wtMeta = document.createElement("span");
        wtMeta.className = "project-meta";

        const wtName = document.createElement("div");
        wtName.className = "wt-name";
        wtName.textContent = wt.isMain ? repo.name : wt.branch;
        wtMeta.appendChild(wtName);

        const wtBranch = document.createElement("div");
        wtBranch.className = "wt-branch";
        wtBranch.appendChild(iconBranch());
        const branchSpan = document.createElement("span");
        branchSpan.textContent = wt.branch;
        wtBranch.appendChild(branchSpan);
        wtMeta.appendChild(wtBranch);

        wtBtn.appendChild(wtMeta);
        wtRow.appendChild(wtBtn);

        if (!wt.isMain && wt.sessionId) {
          const delWtBtn = document.createElement("button");
          delWtBtn.type = "button";
          delWtBtn.className = "row-action-btn";
          delWtBtn.dataset.deleteWorktree = wt.sessionId;
          delWtBtn.dataset.deleteWorktreeName = wt.branch;
          delWtBtn.title = msg("tree.deleteTitle");
          delWtBtn.setAttribute("aria-label", msg("tree.deleteTitle"));
          delWtBtn.appendChild(iconTrash());
          wtRow.appendChild(delWtBtn);
        }

        wtBox.appendChild(wtRow);
      }

      group.appendChild(wtBox);
      projectsEl.appendChild(group);
    }

    projectsEl.prepend(worktreeHl);
    glide(worktreeHl, projectsEl.querySelector<HTMLElement>(".worktree.active"));
  }

  /** 実行中の session のタブだけ `running` を付け直す（DOM を作り直さない） */
  function markRunningRows(): void {
    projectsEl.querySelectorAll<HTMLElement>(".worktree").forEach((el) => {
      el.classList.toggle("running", isSessionRunning(el.dataset.session));
    });
  }
  let prevRunningSessions = new Set<string>();
  const unsubRunning = onRunningSessionsChange((running) => {
    markRunningRows();
    let finished = false;
    for (const sid of prevRunningSessions) {
      if (!running.has(sid)) {
        finished = true;
        break;
      }
    }
    prevRunningSessions = new Set(running);
    if (finished) {
      refreshOpenWorktrees();
    }
  });
  signal.addEventListener("abort", unsubRunning);

  // ---------- スレッド・ファイル描画（すべて textContent） ----------
  function renderEmptyThread(): void {
    threadEl.style.display = "flex";
    const box = document.createElement("div");
    box.className = "empty";
    const h1 = document.createElement("h1");
    h1.textContent = msg("chat.empty");
    box.appendChild(h1);
    if (activeSelection) {
      const p = document.createElement("p");
      const repo = repos.find((r) => r.repoId === activeSelection?.repoId);
      const pathText = repo ? `${repo.name}/${activeSelection.branch}` : activeSelection.branch;
      p.textContent = formatTemplate(msg("chat.emptySub"), {
        host: hostLabel || msg("app.name"),
        path: pathText,
      });
      box.appendChild(p);
    }
    threadEl.replaceChildren(box);
  }

  function renderThreadLoading(): void {
    threadEl.style.display = "flex";
    const loader = document.createElement("div");
    loader.className = "loader";
    loader.setAttribute("role", "status");
    const label = document.createElement("span");
    label.className = "loader-text";
    label.textContent = msg("hist.loading");
    loader.appendChild(label);
    threadEl.replaceChildren(loader);
  }

  function renderThreadMessages(messages: HistMessage[]): void {
    currentMessages = messages;
    loadingThread = false;
    if (messages.length === 0) {
      renderEmptyThread();
      return;
    }

    threadEl.style.display = "block";
    const inner = document.createElement("div");
    inner.className = "thread-inner";

    for (const m of messages) {
      inner.appendChild(
        buildMessageElement(m, {
          msg,
          onOpenFile: options.onOpenFile,
          renderShellMessage: buildShellCard,
        }),
      );
    }

    threadEl.replaceChildren(inner);
  }

  function buildShellCard(m: HistMessage): HTMLElement {
    const card = document.createElement("div");
    card.className = "msg-shell";

    const head = document.createElement("div");
    head.className = "shell-head";
    const prompt = document.createElement("span");
    prompt.className = "prompt";
    prompt.textContent = "$";
    const cmd = document.createElement("span");
    cmd.className = "cmd";
    cmd.textContent = m.role === "user" ? m.content : "";
    head.appendChild(prompt);
    head.appendChild(cmd);

    const status = document.createElement("span");
    if (m.status === "running") {
      status.className = "shell-status running";
      status.textContent = msg("shell.running");
    } else if (m.exitCode !== null) {
      status.className = m.exitCode === 0 ? "shell-status ok" : "shell-status err";
      status.textContent = formatTemplate(msg("shell.exit"), { code: String(m.exitCode) });
    } else if (m.status === "interrupted") {
      status.className = "shell-status err";
      status.textContent = msg("shell.aborted");
    }
    head.appendChild(status);
    card.appendChild(head);

    if (m.role !== "user" && m.content) {
      const out = document.createElement("pre");
      out.className = "shell-out";
      out.textContent = m.content;
      card.appendChild(out);
    }
    return card;
  }

  function renderFileList(entries: FileEntry[], dirPath = ""): void {
    currentFileEntries = entries;
    currentFileDir = dirPath;
    currentOpenFile = null;

    const tree = document.createElement("div");
    tree.className = "ftree";

    const sorted = [...entries].sort((a, b) => {
      if (a.kind !== b.kind) return a.kind === "dir" ? -1 : 1;
      return a.name.localeCompare(b.name);
    });

    for (const entry of sorted) {
      const fullPath = dirPath ? `${dirPath}/${entry.name}` : entry.name;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "fnode";
      if (entry.kind === "dir") {
        btn.dataset.dir = fullPath;
        btn.appendChild(iconChev());
        btn.appendChild(iconFolder());
      } else {
        btn.dataset.path = fullPath;
        btn.appendChild(iconFile());
      }
      const fname = document.createElement("span");
      fname.className = "fname";
      fname.textContent = entry.name;
      btn.appendChild(fname);
      tree.appendChild(btn);
    }

    filesBodyEl.replaceChildren(tree);
  }

  function renderFileContent(file: FileReadResponse): void {
    currentOpenFile = file;

    const bar = document.createElement("div");
    bar.className = "fview-bar";

    const backBtn = document.createElement("button");
    backBtn.type = "button";
    backBtn.className = "fview-back";
    backBtn.dataset.act = "back";
    backBtn.appendChild(iconChev());
    const backSpan = document.createElement("span");
    backSpan.textContent = msg("files.backToList");
    backBtn.appendChild(backSpan);
    bar.appendChild(backBtn);

    const pathSpan = document.createElement("span");
    pathSpan.className = "fview-path";
    pathSpan.title = file.path;
    const bdi = document.createElement("bdi");
    bdi.textContent = file.path;
    pathSpan.appendChild(bdi);
    bar.appendChild(pathSpan);

    const lineCount = file.content.split("\n").length;
    const statSpan = document.createElement("span");
    statSpan.className = "fview-stat";
    const linesSpan = document.createElement("span");
    linesSpan.className = "lines";
    linesSpan.textContent = formatTemplate(msg("files.lines"), { n: String(lineCount) });
    statSpan.appendChild(linesSpan);
    bar.appendChild(statSpan);

    const editorWrap = document.createElement("div");
    editorWrap.className = "editor";

    const gutter = document.createElement("div");
    gutter.className = "ed-gutter";
    gutter.setAttribute("aria-hidden", "true");
    for (let i = 1; i <= lineCount; i++) {
      const ln = document.createElement("div");
      ln.textContent = String(i);
      gutter.appendChild(ln);
    }
    editorWrap.appendChild(gutter);

    const ta = document.createElement("textarea");
    ta.className = "ed-text";
    ta.spellcheck = false;
    ta.setAttribute("autocapitalize", "off");
    ta.setAttribute("autocomplete", "off");
    ta.setAttribute("wrap", "off");
    ta.setAttribute("aria-label", file.path);
    ta.textContent = file.content;
    ta.value = file.content;
    editorWrap.appendChild(ta);

    filesBodyEl.replaceChildren(bar, editorWrap);
  }

  function syncActiveWorktreeDom(): void {
    let activeBtn: HTMLElement | null = null;
    projectsEl.querySelectorAll<HTMLButtonElement>(".worktree").forEach((btn) => {
      const isActive =
        activeSelection !== null &&
        btn.dataset.repo === activeSelection.repoId &&
        btn.dataset.branch === activeSelection.branch;
      btn.classList.toggle("active", isActive);
      if (isActive) {
        activeBtn = btn;
        const group = btn.closest(".tree-group");
        group?.classList.add("open");
        const toggle = group?.querySelector<HTMLButtonElement>("[data-toggle]");
        toggle?.setAttribute("aria-expanded", "true");
      }
    });
    if (activeBtn) {
      glide(worktreeHl, activeBtn);
    } else {
      renderProjects();
    }
  }

  /** 開いていたワークツリー（かリポジトリ）が消えたら、選択を外して空の表示に戻す */
  function clearSelectionIfDeleted(deleted: DeleteTarget): void {
    const sel = activeSelection;
    if (!sel) return;
    const hit = deleted.kind === "repo" ? sel.repoId === deleted.repoId : sel.sessionId === deleted.sessionId;
    if (!hit) return;
    selectionSeq++;
    fileReadSeq++;
    activeSelection = null;
    currentMessages = null;
    loadingThread = false;
    if (manageFiles) {
      currentOpenFile = null;
      currentFileEntries = [];
      currentFileDir = "";
      filesBodyEl.replaceChildren();
    }
    filesWhereEl.textContent = "";
    shellWhereEl.textContent = "";
    if (manageThread) renderEmptyThread();
    options.onSelectSession?.(null, sel.repoId, sel.branch);
  }

  // ---------- ワークツリー選択（古い応答を破棄） ----------
  async function selectWorktree(
    repoId: string,
    branch: string,
    sessionId: string | null,
  ): Promise<void> {
    const token = ++selectionSeq;
    fileReadSeq++;
    // ワークツリーを選んだらチャットに戻る
    issuesPage.close();
    activeSelection = { repoId, branch, sessionId };
    // スマホ：ワークツリーを選んだらドロワーを閉じる（syncRail が上のバーの名前も直す）
    setDrawerOpen(false);
    openRepos.add(repoId);

    // 選択変更時にファイル・スレッドの状態と表示、読み込み状態を初期化
    currentMessages = null;
    loadingThread = false;
    if (manageFiles) {
      currentOpenFile = null;
      currentFileEntries = [];
      currentFileDir = "";
      filesBodyEl.replaceChildren();
    }

    const repo = repos.find((r) => r.repoId === repoId);
    filesWhereEl.textContent = repo ? `${repo.name} (${branch})` : branch;
    shellWhereEl.textContent = branch;

    syncActiveWorktreeDom();
    options.onSelectSession?.(sessionId, repoId, branch);

    if (!sessionId) {
      currentMessages = [];
      if (manageThread) {
        renderEmptyThread();
      }
      return;
    }

    const threadTask =
      manageThread && client.loadThread
        ? (async () => {
            loadingThread = true;
            renderThreadLoading();
            try {
              const msgs = await client.loadThread!(sessionId);
              if (token !== selectionSeq) return;
              renderThreadMessages(msgs);
            } finally {
              if (token === selectionSeq) {
                loadingThread = false;
              }
            }
          })()
        : (manageThread && renderEmptyThread(), Promise.resolve());

    const filesTask =
      manageFiles && client.listFiles
        ? (async () => {
            const entries = await client.listFiles!(sessionId, "");
            if (token !== selectionSeq) return;
            renderFileList(entries, "");
          })()
        : Promise.resolve();

    await Promise.all([threadTask, filesTask]);
  }

  async function openSession(sessionId: string): Promise<void> {
    for (const [repoId, list] of worktreesByRepo.entries()) {
      const found = list.find((w) => w.sessionId === sessionId);
      if (found) {
        await selectWorktree(repoId, found.branch, found.sessionId);
        return;
      }
    }
    await selectWorktree(activeSelection?.repoId ?? "", activeSelection?.branch ?? sessionId, sessionId);
  }

  // ---------- イベント結線 ----------
  projectsEl.addEventListener(
    "click",
    (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      if (!target) return;

      const issuesBtn = target.closest<HTMLButtonElement>("[data-issues]");
      if (issuesBtn?.dataset.issues) {
        openIssuesPage(issuesBtn.dataset.issues);
        return;
      }

      const addTreeBtn = target.closest<HTMLButtonElement>("[data-add-tree]");
      if (addTreeBtn?.dataset.addTree) {
        openTreeCreateModal(addTreeBtn.dataset.addTree, addTreeBtn);
        return;
      }

      const delRepoBtn = target.closest<HTMLButtonElement>("[data-delete-repo]");
      if (delRepoBtn?.dataset.deleteRepo) {
        const repo = repos.find((r) => r.repoId === delRepoBtn.dataset.deleteRepo);
        if (repo) {
          openDeleteConfirmModal({ kind: "repo", repoId: repo.repoId, name: repo.name }, delRepoBtn);
        }
        return;
      }

      const delWtBtn = target.closest<HTMLButtonElement>("[data-delete-worktree]");
      if (delWtBtn?.dataset.deleteWorktree) {
        openDeleteConfirmModal(
          {
            kind: "worktree",
            sessionId: delWtBtn.dataset.deleteWorktree,
            name: delWtBtn.dataset.deleteWorktreeName || delWtBtn.dataset.deleteWorktree,
          },
          delWtBtn,
        );
        return;
      }

      const toggleBtn = target.closest<HTMLButtonElement>("[data-toggle]");
      if (toggleBtn?.dataset.toggle) {
        const repoId = toggleBtn.dataset.toggle;
        if (openRepos.has(repoId)) {
          openRepos.delete(repoId);
          renderProjects();
        } else {
          openRepos.add(repoId);
          renderProjects();
          void refreshWorktrees(repoId);
        }
        return;
      }

      const wtBtn = target.closest<HTMLButtonElement>(".worktree");
      if (wtBtn?.dataset.repo && wtBtn.dataset.branch) {
        void selectWorktree(wtBtn.dataset.repo, wtBtn.dataset.branch, wtBtn.dataset.session ?? null);
      }
    },
    { signal },
  );

  if (manageFiles) {
    filesBodyEl.addEventListener(
      "click",
      (e: MouseEvent) => {
        const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button");
        if (!btn) return;
        if (btn.dataset.act === "back") {
          renderFileList(currentFileEntries, currentFileDir);
          return;
        }
        if (btn.dataset.path && activeSelection?.sessionId && client.readFile) {
          const sid = activeSelection.sessionId;
          const mySeq = ++fileReadSeq;
          const selToken = selectionSeq;
          void client.readFile(sid, btn.dataset.path).then((res) => {
            if (mySeq !== fileReadSeq || selToken !== selectionSeq) return;
            renderFileContent(res);
          });
        }
      },
      { signal },
    );
  }

  // 入力欄（自動リサイズ・シェルモード切替・送信キー）
  function fitHeight(): void {
    inputEl.style.height = "auto";
    inputEl.style.height = `${Math.min(inputEl.scrollHeight, 200)}px`;
  }

  // 送信後に空にする・下書きを戻す・候補を入れるなど、コードで value を変えても input は起きない。
  // そのままだと長文を送ったあとも高さが残るので、value を書き換えたら高さだけ合わせ直す
  const valueDesc = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value");
  if (valueDesc?.get && valueDesc.set) {
    const { get, set } = valueDesc;
    Object.defineProperty(inputEl, "value", {
      configurable: true,
      get(this: HTMLTextAreaElement) {
        return get.call(this);
      },
      set(this: HTMLTextAreaElement, v: string) {
        set.call(this, v);
        fitHeight();
      },
    });
  }

  function autosize(): void {
    fitHeight();
    const isShell = inputEl.value.startsWith("!");
    composerEl.classList.toggle("shell-mode", isShell);
    effortEl.hidden = isShell;
    if (sendBtn.dataset.action !== "chat-abort" && sendBtn.dataset.action !== "shell-abort") {
      const trimmed = isShell ? inputEl.value.slice(1).trim() : inputEl.value.trim();
      sendBtn.disabled = trimmed.length === 0;
    }
  }

  inputEl.addEventListener("input", autosize, { signal });
  inputEl.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (shouldSend(e)) {
        e.preventDefault();
        const text = inputEl.value.trim();
        if (text) {
          options.onSend?.(text);
        }
      }
    },
    { signal },
  );
  sendBtn.addEventListener(
    "click",
    () => {
      if (sendBtn.dataset.action === "chat-abort" || sendBtn.dataset.action === "shell-abort") {
        return;
      }
      const text = inputEl.value.trim();
      if (text) options.onSend?.(text);
    },
    { signal },
  );

  // レール（左端＝サイドバー、右端＝ファイル）の開閉ボタン
  railChat.addEventListener(
    "click",
    () =>
      setSidebarCollapsed(
        isMobileLayout()
          ? document.body.classList.contains("drawer-open")
          : !document.body.classList.contains("nav-collapsed"),
      ),
    { signal },
  );
  railIssues.addEventListener(
    "click",
    () => {
      setDrawerOpen(false);
      if (issuesPage.isOpen()) issuesPage.close();
      else issuesPage.open();
    },
    { signal },
  );
  topbarMenu.addEventListener(
    "click",
    () => setDrawerOpen(!document.body.classList.contains("drawer-open")),
    { signal },
  );
  // タイトルを押してもドロワーが開く
  topbarTitle.addEventListener("click", () => setDrawerOpen(true), { signal });
  topbarIssues.addEventListener(
    "click",
    () => {
      setDrawerOpen(false);
      if (issuesPage.isOpen()) issuesPage.close();
      else issuesPage.open();
    },
    { signal },
  );
  topbarFiles.addEventListener(
    "click",
    () => setFilesOpen(!document.body.classList.contains("files-open")),
    { signal },
  );
  // 背景（暗い部分）を押すとドロワーもファイルも閉じる
  drawerBackdrop.addEventListener(
    "click",
    () => {
      setDrawerOpen(false);
      setFilesOpen(false);
    },
    { signal },
  );
  // スマホ向けレイアウトを出入りするとき、ドロワーの状態を持ち越さない
  const stopMobileWatch = onMobileLayoutChange((mobile) => {
    document.body.classList.remove("drawer-open");
    if (!mobile) {
      setWidth("sidebar", settings.sidebarWidth, false);
      setWidth("files", settings.filePaneWidth, false);
    }
    syncRail();
  });
  signal.addEventListener("abort", stopMobileWatch);
  // 戻るで閉じる順：モーダル → ドロワー → ファイル → Issue の詳細 → Issue のページ
  const drawerIsOpen = (): boolean => document.body.classList.contains("drawer-open");
  const mobileFilesOpen = (): boolean => isMobileLayout() && document.body.classList.contains("files-open");
  backGuard = createBackGuard({
    enabled: isMobileLayout,
    hasLayer: () => modals.active !== null || drawerIsOpen() || mobileFilesOpen() || issuesPage.isOpen(),
    closeTop: () => {
      if (modals.active) closeModal();
      else if (drawerIsOpen()) setDrawerOpen(false);
      else if (mobileFilesOpen()) setFilesOpen(false);
      else if (issuesPage.isOpen() && isMobileLayout() && issuesPage.hasDetail()) issuesPage.closeDetail();
      else if (issuesPage.isOpen()) issuesPage.close();
    },
  });
  backGuard.sync();
  signal.addEventListener("abort", () => backGuard?.destroy());
  railFiles.addEventListener(
    "click",
    () => setFilesOpen(!document.body.classList.contains("files-open")),
    { signal },
  );
  addProjectBtn.addEventListener("click", () => openRepoAddModal(addProjectBtn), { signal });
  railSettings.addEventListener(
    "click",
    () => {
      setDrawerOpen(false);
      openSettingsModal(railSettings);
    },
    { signal },
  );
  // スマホ：サイドバー下の設定ボタン（ドロワーを閉じてから同じ設定画面を開く）
  sidebarSettings.addEventListener(
    "click",
    () => {
      setDrawerOpen(false);
      openSettingsModal(sidebarSettings);
    },
    { signal },
  );
  // スマホ：左端からの右スワイプでドロワーを開き、開いているドロワーの左スワイプで閉じる
  mountDrawerSwipe({
    enabled: isMobileLayout,
    isOpen: () => document.body.classList.contains("drawer-open"),
    setOpen: setDrawerOpen,
    drawerEls: [sidebarEl, drawerBackdrop],
    signal,
  });

  // グローバルキー操作
  document.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.key === "Escape" && modals.active) {
        e.preventDefault();
        closeModal();
        return;
      }
      // スマホ：Escape でドロワー・ファイルを閉じる
      if (
        e.key === "Escape" &&
        (document.body.classList.contains("drawer-open") ||
          (isMobileLayout() && document.body.classList.contains("files-open")))
      ) {
        e.preventDefault();
        setDrawerOpen(false);
        if (isMobileLayout()) setFilesOpen(false);
        return;
      }
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey) {
        const lower = e.key.toLowerCase();
        if (lower === "b") {
          e.preventDefault();
          setSidebarCollapsed(!document.body.classList.contains("nav-collapsed"));
        } else if (lower === "e" && !FILES_PANE_HIDDEN) {
          e.preventDefault();
          setFilesOpen(!document.body.classList.contains("files-open"));
        }
      }
    },
    { signal },
  );

  // 初期状態反映
  document.body.classList.toggle("nav-collapsed", settings.sidebarCollapsed);
  if (FILES_PANE_HIDDEN) settings.filesOpen = false;
  document.body.classList.toggle("files-hidden", FILES_PANE_HIDDEN);
  document.body.classList.toggle("files-open", settings.filesOpen);
  applyI18n();
  autosize();

  return {
    getSettings: () => ({ ...settings }),
    getActiveSelection: () => (activeSelection ? { ...activeSelection } : null),
    getRepos: () => repos.slice(),
    getActiveRepoHarness: () => {
      if (!activeSelection) return null;
      return repos.find((r) => r.repoId === activeSelection?.repoId)?.harness ?? null;
    },
    getActiveThreadLabel: () => {
      if (!activeSelection) return null;
      const repo = repos.find((r) => r.repoId === activeSelection?.repoId);
      return repo ? `${repo.name}/${activeSelection.branch}` : activeSelection.branch;
    },
    setSettings: (patch) => {
      const prevLang = settings.lang;
      Object.assign(settings, patch);
      if (FILES_PANE_HIDDEN) settings.filesOpen = false;
      saveSettings(settings);
      document.body.classList.toggle("nav-collapsed", settings.sidebarCollapsed);
      document.body.classList.toggle("files-open", settings.filesOpen);
      setWidth("sidebar", settings.sidebarWidth, false);
      setWidth("files", settings.filePaneWidth, false);
      applyI18n();
      if (settings.lang !== prevLang) {
        options.onLangChange?.(settings.lang);
      }
    },
    setConnected: (nextConnected, nextHostLabel) => {
      connected = nextConnected;
      if (nextHostLabel !== undefined) hostLabel = nextHostLabel;
      renderConn();
      settingsModal.setConnected(nextConnected);
      issuesPage.setConnected(nextConnected);
    },
    setRepos: (nextRepos, nextWorktrees) => {
      repos = nextRepos.slice();
      issuesPage.setRepos(repos);
      if (nextWorktrees) {
        worktreesByRepo.clear();
        for (const [repoId, list] of Object.entries(nextWorktrees)) {
          worktreesByRepo.set(repoId, list.slice());
          openRepos.add(repoId);
        }
      }
      renderProjects();
    },
    handleCloneProgress,
    handleRepoChanged,
    selectWorktree,
    openSession,
    renderThreadMessages,
    renderFileList,
    renderFileContent,
    openRepoAddModal,
    openTreeCreateModal,
    openDeleteConfirmModal,
    openIssuesPage,
    closeIssuesPage: () => issuesPage.close(),
    openSettingsModal,
    handleSlashCommand: slashCommand,
    getSlashSuggestions: slashSuggestions,
    setHarnessSlashCommands: (commands) => {
      harnessSlashCommands = [...commands];
    },
    closeModal,
    setSidebarCollapsed,
    setFilesOpen,
    shouldSend,
    destroy: () => {
      ac.abort();
    },
  };
}
