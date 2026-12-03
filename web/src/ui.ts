import { t, type Key, type Lang } from "./i18n";
import { buildMessageElement, errorMessageKey, setErrorText } from "./render-message";
import type {
  CloneFailedDetails,
  ErrorBody,
  FileEntry,
  FileReadResponse,
  HarnessKind,
  HistMessage,
  RepoAdd,
  RepoAddResponse,
  RepoCloneProgress,
  RepoDelete,
  RepoInfo,
  SessionExistsDetails,
  TreeCreate,
  TreeDelete,
  WorktreeInfo,
} from "./protocol.gen";

export type FontSize = "small" | "medium" | "large";
export type ThemeMode = "light" | "dark" | "system";
export type SendKey = "enter" | "ctrl-enter" | "shift-enter";

export interface UiSettings {
  lang: Lang;
  fontSize: FontSize;
  theme: ThemeMode;
  sendKey: SendKey;
  sidebarWidth: number;
  filePaneWidth: number;
  sidebarCollapsed: boolean;
  filesOpen: boolean;
}

export type DeleteTarget =
  | { kind: "repo"; repoId: string; name: string }
  | { kind: "worktree"; sessionId: string; name: string };

export interface UiClient {
  listRepos?: () => Promise<RepoInfo[]>;
  addRepo?: (req: RepoAdd) => Promise<RepoAddResponse>;
  deleteRepo?: (req: RepoDelete) => Promise<void>;
  listWorktrees?: (repoId: string) => Promise<WorktreeInfo[]>;
  createWorktree?: (req: TreeCreate) => Promise<{ sessionId?: string | null } | WorktreeInfo | void>;
  deleteWorktree?: (req: TreeDelete) => Promise<void>;
  loadThread?: (sessionId: string) => Promise<HistMessage[]>;
  listFiles?: (sessionId: string, path: string) => Promise<FileEntry[]>;
  readFile?: (sessionId: string, path: string) => Promise<FileReadResponse>;
}

export interface UiOptions {
  client?: UiClient;
  manageThread?: boolean;
  manageFiles?: boolean;
  onOpenFile?: (path: string) => void;
  onForgetToken?: () => void;
  onSelectSession?: (sessionId: string | null, repoId: string, branch: string) => void;
  onSend?: (text: string) => void;
  onLangChange?: (lang: Lang) => void;
  onAiSigninOpen?: () => void;
  onAiSigninClose?: () => void;
}

export interface UiController {
  getSettings: () => UiSettings;
  setSettings: (patch: Partial<UiSettings>) => void;
  getActiveSelection: () => { repoId: string; branch: string; sessionId: string | null } | null;
  getRepos: () => ReadonlyArray<RepoInfo>;
  getActiveRepoHarness: () => HarnessKind | null;
  getActiveThreadLabel: () => string | null;
  setConnected: (connected: boolean, hostLabel?: string) => void;
  setRepos: (repos: RepoInfo[], worktreesByRepo?: Record<string, WorktreeInfo[]>) => void;
  handleCloneProgress: (progress: RepoCloneProgress) => void;
  handleRepoChanged: (repos: RepoInfo[]) => void;
  selectWorktree: (repoId: string, branch: string, sessionId: string | null) => Promise<void>;
  openSession: (sessionId: string) => Promise<void>;
  renderThreadMessages: (messages: HistMessage[]) => void;
  renderFileList: (entries: FileEntry[], dirPath?: string) => void;
  renderFileContent: (file: FileReadResponse) => void;
  openRepoAddModal: (opener?: HTMLElement | null) => void;
  openTreeCreateModal: (repoId: string, opener?: HTMLElement | null) => void;
  openDeleteConfirmModal: (target: DeleteTarget, opener?: HTMLElement | null) => void;
  openSettingsModal: (opener?: HTMLElement | null) => void;
  openAiSigninModal: (opener?: HTMLElement | null) => void;
  closeModal: () => void;
  setSidebarCollapsed: (collapsed: boolean) => void;
  setFilesOpen: (open: boolean) => void;
  shouldSend: (e: KeyboardEvent) => boolean;
  destroy: () => void;
}

const STORAGE_KEY = "remoru.ui";
const TOKEN_STORAGE_KEY = "remoru.token";
const CLOSE_GAP = 60;
const MAIN_MIN = 360;
const DEFAULT_SIDEBAR_W = 264;
const DEFAULT_FILES_W = 400;

const DEFAULT_SETTINGS: UiSettings = {
  lang: "ja",
  fontSize: "medium",
  theme: "system",
  sendKey: "enter",
  sidebarWidth: DEFAULT_SIDEBAR_W,
  filePaneWidth: DEFAULT_FILES_W,
  sidebarCollapsed: false,
  filesOpen: false,
};

const SVG_NS = "http://www.w3.org/2000/svg";

function createSvgIcon(paths: Array<{ tag: "path" | "circle" | "rect"; attrs: Record<string, string> }>, cls?: string): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("fill", "none");
  svg.setAttribute("stroke", "currentColor");
  svg.setAttribute("stroke-width", "2");
  svg.setAttribute("stroke-linecap", "round");
  svg.setAttribute("stroke-linejoin", "round");
  svg.setAttribute("aria-hidden", "true");
  if (cls) svg.setAttribute("class", cls);
  for (const item of paths) {
    const el = document.createElementNS(SVG_NS, item.tag);
    for (const [k, v] of Object.entries(item.attrs)) {
      el.setAttribute(k, v);
    }
    svg.appendChild(el);
  }
  return svg;
}

const iconChev = () => createSvgIcon([{ tag: "path", attrs: { d: "m9 6 6 6-6 6" } }], "chev");
const iconRepo = () =>
  createSvgIcon([
    { tag: "path", attrs: { d: "M4 19.5v-15A2.5 2.5 0 0 1 6.5 2H19a1 1 0 0 1 1 1v18a1 1 0 0 1-1 1H6.5a1 1 0 0 1 0-5H20" } },
    { tag: "path", attrs: { d: "M9 7h6" } },
  ]);
const iconBranch = () =>
  createSvgIcon([
    { tag: "circle", attrs: { cx: "6", cy: "6", r: "2" } },
    { tag: "circle", attrs: { cx: "6", cy: "18", r: "2" } },
    { tag: "circle", attrs: { cx: "18", cy: "8", r: "2" } },
    { tag: "path", attrs: { d: "M6 8v8M18 10c0 4-6 3-10 7" } },
  ]);
const iconPlus = () => createSvgIcon([{ tag: "path", attrs: { d: "M12 5v14M5 12h14" } }]);
const iconTrash = () =>
  createSvgIcon([
    { tag: "path", attrs: { d: "M3 6h18M8 6V4h8v2M6 6l1 14h10l1-14" } },
  ]);
const iconFile = () =>
  createSvgIcon([
    { tag: "path", attrs: { d: "M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8Z" } },
    { tag: "path", attrs: { d: "M14 3v5h5" } },
  ]);
const iconFolder = () =>
  createSvgIcon([
    { tag: "path", attrs: { d: "M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2Z" } },
  ]);

function loadSettings(): UiSettings {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return { ...DEFAULT_SETTINGS };
    const parsed = JSON.parse(raw) as Partial<UiSettings> & { language?: unknown };
    const savedLang: Lang =
      parsed.lang === "en" || parsed.lang === "ja"
        ? parsed.lang
        : parsed.language === "en" || parsed.language === "ja"
          ? parsed.language
          : "ja";
    return {
      lang: savedLang,
      fontSize:
        parsed.fontSize === "small" || parsed.fontSize === "large" || parsed.fontSize === "medium"
          ? parsed.fontSize
          : "medium",
      theme:
        parsed.theme === "light" || parsed.theme === "dark" || parsed.theme === "system"
          ? parsed.theme
          : "system",
      sendKey:
        parsed.sendKey === "ctrl-enter" || parsed.sendKey === "shift-enter" || parsed.sendKey === "enter"
          ? parsed.sendKey
          : "enter",
      sidebarWidth:
        typeof parsed.sidebarWidth === "number" && Number.isFinite(parsed.sidebarWidth)
          ? parsed.sidebarWidth
          : DEFAULT_SIDEBAR_W,
      filePaneWidth:
        typeof parsed.filePaneWidth === "number" && Number.isFinite(parsed.filePaneWidth)
          ? parsed.filePaneWidth
          : DEFAULT_FILES_W,
      sidebarCollapsed: Boolean(parsed.sidebarCollapsed),
      filesOpen: Boolean(parsed.filesOpen),
    };
  } catch {
    return { ...DEFAULT_SETTINGS };
  }
}

function saveSettings(settings: UiSettings): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(settings));
  } catch {
    // ストレージ制限時は無視
  }
}

export function deriveRepoName(url: string): string {
  const trimmed = url.trim().replace(/\/+$/, "").replace(/\.git$/i, "");
  if (!trimmed) return "";
  const slashIdx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf(":"));
  return slashIdx >= 0 ? trimmed.slice(slashIdx + 1) : trimmed;
}

export function isValidRepoUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed || /\s/.test(trimmed)) return false;
  const hasScheme = /^(https?|ssh|git|file):\/\/[^\s/]+.*$/i.test(trimmed);
  const isScp = /^[a-zA-Z0-9._-]+@[a-zA-Z0-9._-]+:[^\s]+$/.test(trimmed);
  if (!hasScheme && !isScp) return false;
  return deriveRepoName(trimmed).length > 0;
}

function extractErrorBody(err: unknown): ErrorBody | null {
  if (!err || typeof err !== "object") return null;
  const rec = err as Record<string, unknown>;
  if (typeof rec.code === "string" && typeof rec.message === "string") {
    return rec as unknown as ErrorBody;
  }
  if (rec.error && typeof rec.error === "object") {
    const inner = rec.error as Record<string, unknown>;
    if (typeof inner.code === "string" && typeof inner.message === "string") {
      return inner as unknown as ErrorBody;
    }
  }
  return null;
}

function isSessionExistsDetails(d: ErrorBody["details"]): d is SessionExistsDetails {
  return Boolean(d && typeof d === "object" && "sessionId" in d && typeof d.sessionId === "string");
}

function isCloneFailedDetails(d: ErrorBody["details"]): d is CloneFailedDetails {
  return Boolean(d && typeof d === "object" && "reason" in d && typeof d.reason === "string");
}

function getEl<T extends HTMLElement = HTMLElement>(id: string): T {
  const el = document.getElementById(id);
  if (!el) throw new Error(`Missing required element #${id}`);
  return el as T;
}

function setText(id: string, value: string): void {
  const el = document.getElementById(id);
  if (el) el.textContent = value;
}

function setTitle(id: string, value: string): void {
  const el = document.getElementById(id);
  if (el) el.title = value;
}

function glide(hl: HTMLElement | null, target: HTMLElement | null, animate = true): void {
  if (!hl) return;
  const box = hl.parentElement;
  if (!target || !target.offsetParent || !box) {
    hl.style.display = "none";
    hl.dataset.vis = "";
    return;
  }
  let x = 0;
  let y = 0;
  let el: HTMLElement | null = target;
  while (el && el !== box) {
    x += el.offsetLeft;
    y += el.offsetTop;
    el = el.offsetParent as HTMLElement | null;
  }
  const wasVisible = hl.dataset.vis === "1";
  hl.style.display = "block";
  void hl.offsetWidth;
  hl.classList.toggle("anim", animate && wasVisible);
  hl.style.transform = `translate(${x}px, ${y}px)`;
  hl.style.width = `${target.offsetWidth}px`;
  hl.style.height = `${target.offsetHeight}px`;
  hl.dataset.vis = "1";
}

function formatTemplate(template: string, vars: Record<string, string>): string {
  let out = template;
  for (const [k, v] of Object.entries(vars)) {
    out = out.replace(`{${k}}`, v);
  }
  return out;
}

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

  // モーダル状態
  interface OpenerDescriptor {
    id?: string;
    addTreeRepoId?: string;
    deleteRepoId?: string;
    deleteWorktreeSessionId?: string;
    toggleRepoId?: string;
    worktreeRepoId?: string;
    worktreeBranch?: string;
    fallbackRepoId?: string;
  }

  let activeModal: HTMLElement | null = null;
  let modalOpener: HTMLElement | null = null;
  let modalOpenerDesc: OpenerDescriptor | null = null;
  let activeSettingsTab: "general" | "extensions" = "general";
  let aiSigninVisible = false;
  let pendingCloneRepoId: string | null = null;
  let treeCreateRepoId: string | null = null;
  let treeCreateModalGen = 0;
  let existingSessionId: string | null = null;
  let deleteTarget: DeleteTarget | null = null;

  // DOM 参照
  const railChat = getEl<HTMLButtonElement>("railChat");
  const railFiles = getEl<HTMLButtonElement>("railFiles");
  const railSettings = getEl<HTMLButtonElement>("railSettings");
  const sidebarEl = getEl<HTMLElement>("sidebar");
  const collapseBtn = getEl<HTMLButtonElement>("collapseBtn");
  const addProjectBtn = getEl<HTMLButtonElement>("addProject");
  const projectsEl = getEl<HTMLElement>("projects");
  const connEl = getEl<HTMLElement>("conn");
  const connTextEl = getEl<HTMLElement>("connText");
  const openSettingsBtn = getEl<HTMLButtonElement>("openSettings");
  const sidebarResizer = getEl<HTMLElement>("sidebarResizer");
  const threadEl = getEl<HTMLElement>("thread");
  const composerEl = getEl<HTMLElement>("composer");
  const inputEl = getEl<HTMLTextAreaElement>("input");
  const shellWhereEl = getEl<HTMLElement>("shellWhere");
  const effortEl = getEl<HTMLElement>("effort");
  const sendBtn = getEl<HTMLButtonElement>("send");
  const filesEl = getEl<HTMLElement>("files");
  const filesWhereEl = getEl<HTMLElement>("filesWhere");
  const filesCloseBtn = getEl<HTMLButtonElement>("filesClose");
  const filesBodyEl = getEl<HTMLElement>("filesBody");
  const filesResizer = getEl<HTMLElement>("filesResizer");

  const settingsOverlay = getEl<HTMLElement>("settings");
  const closeSettingsBtn = getEl<HTMLButtonElement>("closeSettings");
  const settingsNav = getEl<HTMLElement>("settingsNav");
  const paneGeneral = getEl<HTMLElement>("pane-general");
  const paneExtensions = getEl<HTMLElement>("pane-extensions");
  const langSwitch = getEl<HTMLElement>("langSwitch");
  const langThumb = document.getElementById("langThumb");
  const fontSizeSwitch = getEl<HTMLElement>("fontSizeSwitch");
  const themeSwitch = getEl<HTMLElement>("themeSwitch");
  const sendSwitch = getEl<HTMLElement>("sendSwitch");
  const openAiSigninBtn = document.getElementById("openAiSigninBtn") as HTMLButtonElement | null;
  const forgetTokenBtn = getEl<HTMLButtonElement>("forgetTokenBtn");

  const repoAddOverlay = getEl<HTMLElement>("repoAddModal");
  const closeRepoAddBtn = getEl<HTMLButtonElement>("closeRepoAdd");
  const repoAddForm = getEl<HTMLFormElement>("repoAddForm");
  const repoUrlInput = getEl<HTMLInputElement>("repoUrlInput");
  const repoDerivedName = getEl<HTMLElement>("repoDerivedName");
  const repoHarnessSelect = getEl<HTMLSelectElement>("repoHarnessSelect");
  const repoAddProgress = getEl<HTMLElement>("repoAddProgress");
  const repoAddError = getEl<HTMLElement>("repoAddError");
  const repoAddRetryBtn = getEl<HTMLButtonElement>("repoAddRetryBtn");
  const repoAddCancelBtn = getEl<HTMLButtonElement>("repoAddCancelBtn");
  const repoAddSubmitBtn = getEl<HTMLButtonElement>("repoAddSubmitBtn");

  const treeCreateOverlay = getEl<HTMLElement>("treeCreateModal");
  const closeTreeCreateBtn = getEl<HTMLButtonElement>("closeTreeCreate");
  const treeCreateForm = getEl<HTMLFormElement>("treeCreateForm");
  const treeBranchInput = getEl<HTMLInputElement>("treeBranchInput");
  const treeBaseBranchInput = getEl<HTMLInputElement>("treeBaseBranchInput");
  const treeCreateError = getEl<HTMLElement>("treeCreateError");
  const treeOpenExistingBtn = getEl<HTMLButtonElement>("treeOpenExistingBtn");
  const treeCreateCancelBtn = getEl<HTMLButtonElement>("treeCreateCancelBtn");
  const treeCreateSubmitBtn = getEl<HTMLButtonElement>("treeCreateSubmitBtn");

  const deleteConfirmOverlay = getEl<HTMLElement>("deleteConfirmModal");
  const closeDeleteConfirmBtn = getEl<HTMLButtonElement>("closeDeleteConfirm");
  const deleteConfirmTitle = getEl<HTMLElement>("deleteConfirmTitle");
  const deleteConfirmTarget = getEl<HTMLElement>("deleteConfirmTarget");
  const deleteConfirmWarning = getEl<HTMLElement>("deleteConfirmWarning");
  const deleteConfirmError = getEl<HTMLElement>("deleteConfirmError");
  const deleteConfirmCancel = getEl<HTMLButtonElement>("deleteConfirmCancel");
  const deleteConfirmSubmit = getEl<HTMLButtonElement>("deleteConfirmSubmit");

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

  function syncRail(): void {
    const chatOn = !document.body.classList.contains("nav-collapsed");
    const filesOn = document.body.classList.contains("files-open");
    railChat.setAttribute("aria-pressed", String(chatOn));
    railChat.title = msg(chatOn ? "pane.closeSidebar" : "pane.openSidebar");
    railChat.setAttribute("aria-label", railChat.title);
    railFiles.setAttribute("aria-pressed", String(filesOn));
    railFiles.title = msg(filesOn ? "pane.closeFiles" : "pane.openFiles");
    railFiles.setAttribute("aria-label", railFiles.title);
    railSettings.title = msg("rail.settings");
    railSettings.setAttribute("aria-label", railSettings.title);
  }

  function setSidebarCollapsed(collapsed: boolean): void {
    settings.sidebarCollapsed = collapsed;
    document.body.classList.toggle("nav-collapsed", collapsed);
    saveSettings(settings);
    syncRail();
  }

  function setFilesOpen(open: boolean): void {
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

  function maxWidth(name: "sidebar" | "files"): number {
    const pn = panels[name];
    return Math.max(pn.min, Math.min(pn.max, window.innerWidth - otherWidth(name) - MAIN_MIN));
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
  function applyFontSize(): void {
    document.documentElement.dataset.fs = settings.fontSize;
    fontSizeSwitch.querySelectorAll<HTMLButtonElement>("button[data-fs]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.fs === settings.fontSize));
    });
  }

  function applyTheme(): void {
    document.documentElement.dataset.theme = settings.theme;
    themeSwitch.querySelectorAll<HTMLButtonElement>("button[data-theme]").forEach((b) => {
      b.setAttribute("aria-pressed", String(b.dataset.theme === settings.theme));
    });
  }

  function applySendKey(): void {
    sendSwitch.querySelectorAll<HTMLButtonElement>("button[data-send]").forEach((b) => {
      b.setAttribute("aria-checked", String(b.dataset.send === settings.sendKey));
    });
  }

  function shouldSend(e: KeyboardEvent): boolean {
    if (e.key !== "Enter" || e.isComposing) return false;
    if (settings.sendKey === "ctrl-enter") return e.ctrlKey || e.metaKey;
    if (settings.sendKey === "shift-enter") return e.shiftKey;
    return !e.shiftKey && !e.ctrlKey && !e.metaKey;
  }

  function renderConn(): void {
    connEl.classList.toggle("off", !connected);
    connTextEl.textContent = msg(connected ? "conn.connected" : "conn.offline");
    connEl.title = hostLabel;
  }

  function applyI18n(): void {
    document.documentElement.lang = settings.lang;
    setText("brandName", msg("app.name"));
    setText("projectsLabel", msg("sidebar.projects"));
    setTitle("addProject", msg("sidebar.addProject"));
    addProjectBtn.setAttribute("aria-label", msg("sidebar.addProject"));
    setTitle("collapseBtn", msg("pane.closeSidebar"));
    collapseBtn.setAttribute("aria-label", msg("pane.closeSidebar"));
    setText("sidebarSettingsLabel", msg("sidebar.settings"));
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
    setTitle("filesClose", msg("pane.closeFiles"));
    filesCloseBtn.setAttribute("aria-label", msg("pane.closeFiles"));

    // SCR-014 設定
    setText("settingsTitle", msg("settings.title"));
    closeSettingsBtn.setAttribute("aria-label", msg("common.close"));
    setText("tabGeneralLabel", msg("settings.tabGeneral"));
    setText("tabExtensionsLabel", msg("settings.tabExtensions"));
    setText("langLabel", msg("settings.language"));
    setText("langDesc", msg("settings.languageDesc"));
    setText("fontSizeLabel", msg("settings.fontSize"));
    setText("fontSizeDesc", msg("settings.fontSizeDesc"));
    setText("fsSmallBtn", msg("settings.fontSizeSmall"));
    setText("fsMediumBtn", msg("settings.fontSizeMedium"));
    setText("fsLargeBtn", msg("settings.fontSizeLarge"));
    setText("themeLabel", msg("settings.theme"));
    setText("themeDesc", msg("settings.themeDesc"));
    setText("themeLightBtn", msg("settings.themeLight"));
    setText("themeDarkBtn", msg("settings.themeDark"));
    setText("themeSystemBtn", msg("settings.themeSystem"));
    setText("sendKeyLabel", msg("settings.sendKey"));
    setText("sendKeyDesc", msg("settings.sendKeyDesc"));
    setText("sendEnterLabel", msg("settings.sendEnter"));
    setText("sendCtrlEnterLabel", msg("settings.sendCtrlEnter"));
    setText("sendShiftEnterLabel", msg("settings.sendShiftEnter"));
    setText("aiSigninSettingLabel", msg("settings.aiSignin"));
    setText("aiSigninSettingDesc", msg("settings.aiSigninDesc"));
    if (openAiSigninBtn) openAiSigninBtn.textContent = msg("settings.openAiSignin");
    forgetTokenBtn.textContent = msg("settings.forgetToken");

    langSwitch.querySelectorAll<HTMLButtonElement>("button[data-lang]").forEach((b) => {
      if (b.dataset.lang === "ja") {
        b.textContent = msg("settings.languageJa");
      } else if (b.dataset.lang === "en") {
        b.textContent = msg("settings.languageEn");
      }
      b.setAttribute("aria-pressed", String(b.dataset.lang === settings.lang));
    });
    glide(langThumb, langSwitch.querySelector<HTMLElement>('[aria-pressed="true"]'));

    // SCR-008 リポジトリ登録
    setText("repoAddTitle", msg("repo.addTitle"));
    closeRepoAddBtn.setAttribute("aria-label", msg("common.close"));
    setText("repoUrlLabel", msg("repo.url"));
    setText("repoHarnessLabel", msg("repo.harness"));
    repoAddRetryBtn.textContent = msg("repo.retry");
    repoAddCancelBtn.textContent = msg("common.cancel");
    repoAddSubmitBtn.textContent = msg("repo.add");

    // SCR-009 ワークツリー作成
    setText("treeCreateTitle", msg("tree.createTitle"));
    closeTreeCreateBtn.setAttribute("aria-label", msg("common.close"));
    setText("treeBranchLabel", msg("tree.branch"));
    setText("treeBaseBranchLabel", msg("tree.baseBranch"));
    treeOpenExistingBtn.textContent = msg("tree.openExisting");
    treeCreateCancelBtn.textContent = msg("common.cancel");
    treeCreateSubmitBtn.textContent = msg("tree.create");

    // SCR-010 削除確認
    closeDeleteConfirmBtn.setAttribute("aria-label", msg("common.close"));
    deleteConfirmCancel.textContent = msg("common.stop");
    deleteConfirmSubmit.textContent = msg("common.delete");
    if (deleteTarget) renderDeleteConfirmCopy();

    syncRail();
    applyFontSize();
    applyTheme();
    applySendKey();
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

  // ---------- モーダル共通管理 ----------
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
        matched =
          Array.from(projectsEl.querySelectorAll<HTMLButtonElement>("[data-add-tree]")).find(
            (b) => b.dataset.addTree === desc.addTreeRepoId,
          ) ?? null;
      } else if (desc.deleteRepoId) {
        matched =
          Array.from(projectsEl.querySelectorAll<HTMLButtonElement>("[data-delete-repo]")).find(
            (b) => b.dataset.deleteRepo === desc.deleteRepoId,
          ) ?? null;
      } else if (desc.deleteWorktreeSessionId) {
        matched =
          Array.from(projectsEl.querySelectorAll<HTMLButtonElement>("[data-delete-worktree]")).find(
            (b) => b.dataset.deleteWorktree === desc.deleteWorktreeSessionId,
          ) ?? null;
      } else if (desc.toggleRepoId) {
        matched =
          Array.from(projectsEl.querySelectorAll<HTMLButtonElement>("[data-toggle]")).find(
            (b) => b.dataset.toggle === desc.toggleRepoId,
          ) ?? null;
      } else if (desc.worktreeRepoId && desc.worktreeBranch) {
        matched =
          Array.from(projectsEl.querySelectorAll<HTMLButtonElement>(".worktree")).find(
            (b) => b.dataset.repo === desc.worktreeRepoId && b.dataset.branch === desc.worktreeBranch,
          ) ?? null;
      }
      if (isFocusableElement(matched)) return matched;

      if (desc.fallbackRepoId) {
        const repoToggle =
          Array.from(projectsEl.querySelectorAll<HTMLButtonElement>("[data-toggle]")).find(
            (b) => b.dataset.toggle === desc.fallbackRepoId,
          ) ?? null;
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

  function invalidateTreeCreateModal(): void {
    treeCreateModalGen++;
    treeCreateRepoId = null;
    existingSessionId = null;
  }

  function syncAiSigninVisibility(): void {
    const nextVisible = activeModal === settingsOverlay && activeSettingsTab === "extensions";
    if (nextVisible === aiSigninVisible) return;
    aiSigninVisible = nextVisible;
    if (nextVisible) {
      options.onAiSigninOpen?.();
    } else {
      options.onAiSigninClose?.();
    }
  }

  function openModal(overlay: HTMLElement, opener?: HTMLElement | null): void {
    if (activeModal && activeModal !== overlay) {
      if (activeModal === treeCreateOverlay) {
        invalidateTreeCreateModal();
      }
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
    syncAiSigninVisibility();
    focusFirstInModal(overlay);
  }

  function closeModal(): void {
    if (!activeModal) return;
    const closing = activeModal;
    closing.classList.remove("open");
    activeModal = null;
    if (closing === treeCreateOverlay) {
      invalidateTreeCreateModal();
    }
    syncAiSigninVisibility();
    const prev = modalOpener;
    const desc = modalOpenerDesc;
    modalOpener = null;
    modalOpenerDesc = null;
    const target = resolveOpenerFocusTarget(prev, desc);
    target?.focus();
  }

  for (const [overlay, closeBtn] of [
    [settingsOverlay, closeSettingsBtn],
    [repoAddOverlay, closeRepoAddBtn],
    [treeCreateOverlay, closeTreeCreateBtn],
    [deleteConfirmOverlay, closeDeleteConfirmBtn],
  ] as const) {
    closeBtn.addEventListener("click", () => closeModal(), { signal });
    overlay.addEventListener(
      "click",
      (e: MouseEvent) => {
        if (e.target === overlay) closeModal();
      },
      { signal },
    );
  }

  // ---------- SCR-014 設定タブ ----------
  function setSettingsTab(tab: "general" | "extensions", focus = false): void {
    activeSettingsTab = tab;
    settingsNav.querySelectorAll<HTMLButtonElement>("[role=tab]").forEach((b) => {
      const on = b.dataset.tab === tab;
      b.setAttribute("aria-selected", String(on));
      b.tabIndex = on ? 0 : -1;
      if (on && focus) b.focus();
    });
    paneGeneral.hidden = tab !== "general";
    paneExtensions.hidden = tab !== "extensions";
    if (tab === "general") {
      glide(langThumb, langSwitch.querySelector<HTMLElement>('[aria-pressed="true"]'), false);
    }
    syncAiSigninVisibility();
  }

  function openSettingsModal(opener?: HTMLElement | null): void {
    setSettingsTab(activeSettingsTab);
    openModal(settingsOverlay, opener);
  }

  function openAiSigninModal(opener?: HTMLElement | null): void {
    setSettingsTab("extensions");
    openModal(settingsOverlay, opener);
  }

  settingsNav.addEventListener(
    "click",
    (e: MouseEvent) => {
      const target = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("[role=tab]");
      if (target && (target.dataset.tab === "general" || target.dataset.tab === "extensions")) {
        setSettingsTab(target.dataset.tab);
      }
    },
    { signal },
  );

  settingsNav.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      const tabs = Array.from(settingsNav.querySelectorAll<HTMLButtonElement>("[role=tab]"));
      const idx = tabs.findIndex((b) => b.dataset.tab === activeSettingsTab);
      const step =
        e.key === "ArrowDown" || e.key === "ArrowRight"
          ? 1
          : e.key === "ArrowUp" || e.key === "ArrowLeft"
            ? -1
            : 0;
      if (!step || idx < 0) return;
      e.preventDefault();
      const next = tabs[(idx + step + tabs.length) % tabs.length];
      if (next.dataset.tab === "general" || next.dataset.tab === "extensions") {
        setSettingsTab(next.dataset.tab, true);
      }
    },
    { signal },
  );

  langSwitch.addEventListener(
    "click",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-lang]");
      if (!btn) return;
      const lang = btn.dataset.lang;
      if (lang !== "ja" && lang !== "en") return;
      const changed = settings.lang !== lang;
      settings.lang = lang;
      saveSettings(settings);
      applyI18n();
      if (changed) {
        options.onLangChange?.(settings.lang);
      }
    },
    { signal },
  );

  fontSizeSwitch.addEventListener(
    "click",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-fs]");
      if (!btn) return;
      const fs = btn.dataset.fs;
      if (fs !== "small" && fs !== "medium" && fs !== "large") return;
      settings.fontSize = fs;
      saveSettings(settings);
      applyFontSize();
    },
    { signal },
  );

  themeSwitch.addEventListener(
    "click",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-theme]");
      if (!btn) return;
      const theme = btn.dataset.theme;
      if (theme !== "light" && theme !== "dark" && theme !== "system") return;
      settings.theme = theme;
      saveSettings(settings);
      applyTheme();
    },
    { signal },
  );

  sendSwitch.addEventListener(
    "click",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-send]");
      if (!btn) return;
      const sk = btn.dataset.send;
      if (sk !== "enter" && sk !== "ctrl-enter" && sk !== "shift-enter") return;
      settings.sendKey = sk;
      saveSettings(settings);
      applySendKey();
    },
    { signal },
  );

  openAiSigninBtn?.addEventListener(
    "click",
    () => {
      setSettingsTab("extensions", true);
    },
    { signal },
  );

  forgetTokenBtn.addEventListener(
    "click",
    () => {
      try {
        localStorage.removeItem(TOKEN_STORAGE_KEY);
        sessionStorage.removeItem(TOKEN_STORAGE_KEY);
      } catch {
        // ignore
      }
      options.onForgetToken?.();
    },
    { signal },
  );

  // ---------- SCR-008 リポジトリ登録 ----------
  function resetRepoAddState(): void {
    pendingCloneRepoId = null;
    repoUrlInput.value = "";
    repoHarnessSelect.value = "pi";
    repoDerivedName.hidden = true;
    repoDerivedName.textContent = "";
    repoAddProgress.hidden = true;
    repoAddProgress.textContent = "";
    repoAddError.hidden = true;
    repoAddError.textContent = "";
    repoAddRetryBtn.hidden = true;
    repoAddSubmitBtn.disabled = false;
  }

  function openRepoAddModal(opener?: HTMLElement | null): void {
    resetRepoAddState();
    openModal(repoAddOverlay, opener);
  }

  repoUrlInput.addEventListener(
    "input",
    () => {
      const derived = deriveRepoName(repoUrlInput.value);
      repoDerivedName.hidden = !derived;
      repoDerivedName.textContent = derived;
      repoAddError.hidden = true;
      repoAddError.textContent = "";
      repoAddRetryBtn.hidden = true;
    },
    { signal },
  );

  async function submitRepoAdd(): Promise<void> {
    const url = repoUrlInput.value.trim();
    const harness = repoHarnessSelect.value as HarnessKind;
    repoAddError.hidden = true;
    repoAddError.textContent = "";
    repoAddRetryBtn.hidden = true;

    if (!isValidRepoUrl(url)) {
      repoAddError.textContent = msg("repo.invalidUrl");
      repoAddError.hidden = false;
      return;
    }

    const derived = deriveRepoName(url);
    if (repos.some((r) => r.name.toLowerCase() === derived.toLowerCase())) {
      repoAddError.textContent = msg("repo.duplicate");
      repoAddError.hidden = false;
      return;
    }

    if (!client.addRepo) return;

    repoAddSubmitBtn.disabled = true;
    repoAddProgress.textContent = msg("repo.progress");
    repoAddProgress.hidden = false;

    try {
      const res = await client.addRepo({ url, harness });
      pendingCloneRepoId = res.repoId;
      if (res.status === "ready") {
        pendingCloneRepoId = null;
        if (activeModal === repoAddOverlay) closeModal();
      } else if (res.status === "failed") {
        pendingCloneRepoId = null;
        repoAddProgress.hidden = true;
        repoAddError.textContent = msg("repo.cloneFailed");
        repoAddError.hidden = false;
        repoAddRetryBtn.hidden = false;
        repoAddSubmitBtn.disabled = false;
      }
    } catch (err) {
      pendingCloneRepoId = null;
      repoAddProgress.hidden = true;
      const body = extractErrorBody(err);
      if (body?.code === "CLONE_FAILED") {
        // details.reason は git の失敗理由（ホストが整形した構造化情報）なので補足として本文に添える
        const reason = isCloneFailedDetails(body.details) ? body.details.reason : "";
        setErrorText(
          repoAddError,
          reason ? `${msg("repo.cloneFailed")}: ${reason}` : msg("repo.cloneFailed"),
          body.message,
        );
        repoAddRetryBtn.hidden = false;
      } else if (body?.code === "INVALID_PARAM") {
        setErrorText(repoAddError, msg("repo.invalidUrl"), body.message);
      } else {
        setErrorText(
          repoAddError,
          body ? msg(errorMessageKey(body.code)) : msg("repo.cloneFailed"),
          body?.message,
        );
        repoAddRetryBtn.hidden = false;
      }
      repoAddError.hidden = false;
      repoAddSubmitBtn.disabled = false;
    }
  }

  repoAddForm.addEventListener(
    "submit",
    (e: Event) => {
      e.preventDefault();
      void submitRepoAdd();
    },
    { signal },
  );
  repoAddRetryBtn.addEventListener("click", () => void submitRepoAdd(), { signal });
  repoAddCancelBtn.addEventListener("click", () => closeModal(), { signal });

  function handleCloneProgress(progress: RepoCloneProgress): void {
    if (pendingCloneRepoId && progress.repoId !== pendingCloneRepoId) return;
    const phaseKey: Record<RepoCloneProgress["phase"], Key> = {
      connecting: "repo.progressConnecting",
      receiving: "repo.progressReceiving",
      checkout: "repo.progressCheckout",
      done: "repo.progressDone",
    };
    const label = msg(phaseKey[progress.phase]);
    repoAddProgress.textContent = progress.message ? `${label} (${progress.message})` : label;
    repoAddProgress.hidden = false;
    if (progress.phase === "done" && pendingCloneRepoId === progress.repoId) {
      pendingCloneRepoId = null;
      if (activeModal === repoAddOverlay) closeModal();
    }
  }

  function handleRepoChanged(nextRepos: RepoInfo[]): void {
    repos = nextRepos.slice();
    if (pendingCloneRepoId) {
      const target = repos.find((r) => r.repoId === pendingCloneRepoId);
      if (target?.status === "ready") {
        pendingCloneRepoId = null;
        if (activeModal === repoAddOverlay) closeModal();
      } else if (target?.status === "failed") {
        pendingCloneRepoId = null;
        repoAddProgress.hidden = true;
        repoAddError.textContent = msg("repo.cloneFailed");
        repoAddError.hidden = false;
        repoAddRetryBtn.hidden = false;
        repoAddSubmitBtn.disabled = false;
      }
    }
    renderProjects();
  }

  // ---------- SCR-009 ワークツリー作成 ----------
  function openTreeCreateModal(repoId: string, opener?: HTMLElement | null): void {
    treeCreateModalGen++;
    treeCreateRepoId = repoId;
    existingSessionId = null;
    const repo = repos.find((r) => r.repoId === repoId);
    treeBranchInput.value = "";
    treeBaseBranchInput.value = repo?.defaultBranch ?? "main";
    treeCreateError.hidden = true;
    treeCreateError.textContent = "";
    treeOpenExistingBtn.hidden = true;
    treeCreateSubmitBtn.disabled = false;
    openModal(treeCreateOverlay, opener);
  }

  treeBranchInput.addEventListener(
    "input",
    () => {
      existingSessionId = null;
      treeCreateError.hidden = true;
      treeCreateError.textContent = "";
      treeOpenExistingBtn.hidden = true;
    },
    { signal },
  );

  treeCreateForm.addEventListener(
    "submit",
    async (e: Event) => {
      e.preventDefault();
      if (!treeCreateRepoId) return;
      const reqRepoId = treeCreateRepoId;
      const reqGen = treeCreateModalGen;
      const branch = treeBranchInput.value.trim();
      const baseBranch = treeBaseBranchInput.value.trim();
      if (!branch) return;

      treeCreateError.hidden = true;
      treeCreateError.textContent = "";
      treeOpenExistingBtn.hidden = true;
      existingSessionId = null;

      if (!client.createWorktree) return;
      treeCreateSubmitBtn.disabled = true;

      try {
        const res = await client.createWorktree({
          repoId: reqRepoId,
          branch,
          baseBranch,
        });
        if (reqGen !== treeCreateModalGen || activeModal !== treeCreateOverlay) {
          return;
        }
        closeModal();
        const selBefore = selectionSeq;
        if (client.listWorktrees) {
          const list = await client.listWorktrees(reqRepoId);
          worktreesByRepo.set(reqRepoId, list);
          renderProjects();
        }
        const createdSessionId =
          res && typeof res === "object" && "sessionId" in res && typeof res.sessionId === "string"
            ? res.sessionId
            : null;
        if (createdSessionId && selBefore === selectionSeq) {
          await selectWorktree(reqRepoId, branch, createdSessionId);
        }
      } catch (err) {
        if (reqGen !== treeCreateModalGen || activeModal !== treeCreateOverlay) {
          return;
        }
        const body = extractErrorBody(err);
        if (body?.code === "SESSION_EXISTS" && isSessionExistsDetails(body.details)) {
          existingSessionId = body.details.sessionId;
          setErrorText(treeCreateError, msg("tree.exists"), body.message);
          treeCreateError.hidden = false;
          treeOpenExistingBtn.textContent = msg("tree.openExisting");
          treeOpenExistingBtn.hidden = false;
        } else {
          setErrorText(treeCreateError, msg(errorMessageKey(body?.code)), body?.message);
          treeCreateError.hidden = false;
        }
      } finally {
        if (reqGen === treeCreateModalGen && activeModal === treeCreateOverlay) {
          treeCreateSubmitBtn.disabled = false;
        }
      }
    },
    { signal },
  );

  treeOpenExistingBtn.addEventListener(
    "click",
    () => {
      const sid = existingSessionId;
      closeModal();
      if (sid) {
        void openSession(sid);
      }
    },
    { signal },
  );

  treeCreateCancelBtn.addEventListener("click", () => closeModal(), { signal });

  // ---------- SCR-010 削除確認 ----------
  function renderDeleteConfirmCopy(): void {
    if (!deleteTarget) return;
    deleteConfirmTitle.textContent = msg(
      deleteTarget.kind === "repo" ? "repo.deleteTitle" : "tree.deleteTitle",
    );
    deleteConfirmTarget.textContent = deleteTarget.name;
    const warningKey: Key = deleteTarget.kind === "repo" ? "repo.deleteWarning" : "tree.deleteWarning";
    deleteConfirmWarning.textContent = formatTemplate(msg(warningKey), { name: deleteTarget.name });
  }

  function openDeleteConfirmModal(target: DeleteTarget, opener?: HTMLElement | null): void {
    deleteTarget = target;
    deleteConfirmError.hidden = true;
    deleteConfirmError.textContent = "";
    deleteConfirmSubmit.disabled = false;
    renderDeleteConfirmCopy();
    openModal(deleteConfirmOverlay, opener);
  }

  deleteConfirmCancel.addEventListener("click", () => closeModal(), { signal });

  deleteConfirmSubmit.addEventListener(
    "click",
    async () => {
      if (!deleteTarget) return;
      deleteConfirmError.hidden = true;
      deleteConfirmError.textContent = "";
      deleteConfirmSubmit.disabled = true;

      try {
        if (deleteTarget.kind === "repo") {
          await client.deleteRepo?.({ repoId: deleteTarget.repoId });
        } else {
          await client.deleteWorktree?.({ sessionId: deleteTarget.sessionId });
        }
        closeModal();
      } catch (err) {
        const body = extractErrorBody(err);
        setErrorText(deleteConfirmError, msg(errorMessageKey(body?.code)), body?.message);
        deleteConfirmError.hidden = false;
      } finally {
        deleteConfirmSubmit.disabled = false;
      }
    },
    { signal },
  );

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

  // ---------- ワークツリー選択（古い応答を破棄） ----------
  async function selectWorktree(
    repoId: string,
    branch: string,
    sessionId: string | null,
  ): Promise<void> {
    const token = ++selectionSeq;
    fileReadSeq++;
    activeSelection = { repoId, branch, sessionId };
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
          if (client.listWorktrees && !worktreesByRepo.has(repoId)) {
            const seq = (repoTreeLoadSeq.get(repoId) ?? 0) + 1;
            repoTreeLoadSeq.set(repoId, seq);
            void client.listWorktrees(repoId).then((list) => {
              if (repoTreeLoadSeq.get(repoId) !== seq) return;
              worktreesByRepo.set(repoId, list);
              renderProjects();
            });
          }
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
  function autosize(): void {
    inputEl.style.height = "auto";
    inputEl.style.height = `${Math.min(inputEl.scrollHeight, 200)}px`;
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

  // レール・ヘッダ・ボタン
  collapseBtn.addEventListener("click", () => setSidebarCollapsed(true), { signal });
  railChat.addEventListener(
    "click",
    () => setSidebarCollapsed(!document.body.classList.contains("nav-collapsed")),
    { signal },
  );
  railFiles.addEventListener(
    "click",
    () => setFilesOpen(!document.body.classList.contains("files-open")),
    { signal },
  );
  filesCloseBtn.addEventListener("click", () => setFilesOpen(false), { signal });
  addProjectBtn.addEventListener("click", () => openRepoAddModal(addProjectBtn), { signal });
  openSettingsBtn.addEventListener("click", () => openSettingsModal(openSettingsBtn), { signal });
  railSettings.addEventListener("click", () => openSettingsModal(railSettings), { signal });

  // グローバルキー操作
  document.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.key === "Escape" && activeModal) {
        e.preventDefault();
        closeModal();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey) {
        const lower = e.key.toLowerCase();
        if (lower === "b") {
          e.preventDefault();
          setSidebarCollapsed(!document.body.classList.contains("nav-collapsed"));
        } else if (lower === "e") {
          e.preventDefault();
          setFilesOpen(!document.body.classList.contains("files-open"));
        }
      }
    },
    { signal },
  );

  // 初期状態反映
  document.body.classList.toggle("nav-collapsed", settings.sidebarCollapsed);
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
    },
    setRepos: (nextRepos, nextWorktrees) => {
      repos = nextRepos.slice();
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
    openSettingsModal,
    openAiSigninModal,
    closeModal,
    setSidebarCollapsed,
    setFilesOpen,
    shouldSend,
    destroy: () => {
      if (aiSigninVisible) {
        aiSigninVisible = false;
        options.onAiSigninClose?.();
      }
      ac.abort();
    },
  };
}
