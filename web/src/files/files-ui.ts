import {
  errorMessageKey,
  extractErrorBody,
  formatTemplate,
  iconChev,
  iconFile,
  iconFolder,
  type Key,
  type Lang,
  setErrorText,
  t,
} from "../core";
import type {
  ChatChunk,
  Envelope,
  ErrorBody,
  FileChanged,
  FileConflictDetails,
  FileEntry,
  FileList,
  FileListResponse,
  FileRead,
  FileReadResponse,
  FileSave,
  HistLoadResponse,
  HistMessage,
} from "../protocol.gen";
import { resolveConflictModalDom } from "./conflict-dom";
import { lineDiff } from "./diff";
import { applyTabIndent } from "./indent";
import { ancestorDirsOf, isBinaryOrTooLarge, parentDirOf } from "./paths";
import { sha256Hex } from "./sha256";
import { createSkeletonCode, createSkeletonTree } from "./skeleton";

export { lineDiff, type LineDiffResult } from "./diff";
export { applyTabIndent, type TabIndentResult } from "./indent";
export { MAX_FILE_BYTES } from "./paths";
export { sha256Hex } from "./sha256";

export interface FilesUiTransport {
  request<T = unknown>(type: string, data: unknown): Promise<T>;
  onMessage(listener: (env: Envelope) => void): () => void;
}

export interface FilesUiOptions {
  transport: FilesUiTransport;
  filesBodyEl: HTMLElement;
  threadEl: HTMLElement;
  conflictModalEl?: HTMLElement | null;
  getLang: () => Lang;
  isConnected: () => boolean;
  isFilesOpen: () => boolean;
  setFilesOpen: (open: boolean) => void;
  getHistoryMessages?: () => ReadonlyArray<HistMessage>;
}

export interface FilesUiController {
  setSession(sessionId: string | null): void;
  openFile(path: string): Promise<void>;
  saveCurrentFile(): Promise<boolean>;
  backToTree(): void;
  setLang(lang: Lang): void;
  setConnected(connected: boolean): void;
  handleEnvelope(env: Envelope): void;
  hasDraft(sessionId: string, path: string): boolean;
  getDraft(sessionId: string, path: string): string | null;
  getOpenFilePath(): string | null;
  /** 保存していない編集か、答えていない衝突の確認があるか（画面を読み直してよいかの判定に使う） */
  hasUnsaved(): boolean;
  destroy(): void;
}

interface DraftEntry {
  content: string;
  baseRev: string;
  baseContent: string;
}

interface OpenFileState {
  sessionId: string;
  path: string;
  baseRev: string;
  baseContent: string;
}

interface ConvEditStat {
  added: number;
  removed: number;
}

type ConflictResolution = "overwrite" | "reload" | "cancel";

interface ConflictNote {
  path: string;
  resolution: ConflictResolution;
}

interface PendingConflict {
  sessionId: string;
  path: string;
  draftContent: string;
  currentRev: string;
  currentContent: string;
  busy: boolean;
}

/**
 * 行ごとの差分を返す（LCS）。`added` は `after` 側で追加された 1-based の行番号集合。
 */

/**
 * エディタの Tab（2字下げ）/ Shift+Tab（2字戻し）を文字列と選択範囲へ適用する。
 */

function isFileConflictDetails(d: ErrorBody["details"]): d is FileConflictDetails {
  return Boolean(
    d &&
      typeof d === "object" &&
      "currentRev" in d &&
      typeof d.currentRev === "string" &&
      "currentContent" in d &&
      typeof d.currentContent === "string",
  );
}

function isFileChangedData(data: unknown): data is FileChanged {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return typeof rec.sessionId === "string" && Array.isArray(rec.changes);
}

function isChatChunkData(data: unknown): data is ChatChunk {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return (
    typeof rec.sessionId === "string" &&
    Boolean(rec.part && typeof rec.part === "object")
  );
}

function isHistLoadData(data: unknown): data is HistLoadResponse {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return Array.isArray(rec.messages);
}

export function mountFilesUi(options: FilesUiOptions): FilesUiController {
  const { transport, filesBodyEl, threadEl } = options;
  const ac = new AbortController();
  const { signal } = ac;

  const conflictDom = resolveConflictModalDom(options.conflictModalEl);

  let explicitLang: Lang = options.getLang();
  let connected: boolean = options.isConnected();
  let activeSessionId: string | null = null;
  let sessionGen = 0;
  let fileReadGen = 0;
  let openFile: OpenFileState | null = null;
  let loadingFilePath: string | null = null;
  let openFileError: { path: string; errorKey: Key; rawMessage?: string | null } | null = null;
  let saveInFlight = false;
  let pendingConflict: PendingConflict | null = null;
  let conflictOpener: HTMLElement | null = null;
  let isRemountingNotes = false;
  let disposed = false;

  // セッションごとの状態（ワークツリーを移っても下書き・編集履歴は残す）
  const entriesBySession = new Map<string, Map<string, FileEntry[]>>();
  const openDirsBySession = new Map<string, Set<string>>();
  const loadingDirs = new Set<string>();
  const draftsBySession = new Map<string, Map<string, DraftEntry>>();
  const convEditedBySession = new Map<string, Map<string, ConvEditStat>>();
  const changedPathsBySession = new Map<string, Set<string>>();
  const conflictNotesBySession = new Map<string, ConflictNote[]>();

  function currentLang(): Lang {
    return options.getLang ? options.getLang() : explicitLang;
  }

  function msg(key: Key): string {
    return t(currentLang(), key);
  }

  function currentConnected(): boolean {
    return options.isConnected ? options.isConnected() : connected;
  }

  function getDirCache(sessionId: string): Map<string, FileEntry[]> {
    let map = entriesBySession.get(sessionId);
    if (!map) {
      map = new Map();
      entriesBySession.set(sessionId, map);
    }
    return map;
  }

  function getOpenDirs(sessionId: string): Set<string> {
    let set = openDirsBySession.get(sessionId);
    if (!set) {
      set = new Set();
      openDirsBySession.set(sessionId, set);
    }
    return set;
  }

  function getDraftMap(sessionId: string): Map<string, DraftEntry> {
    let map = draftsBySession.get(sessionId);
    if (!map) {
      map = new Map();
      draftsBySession.set(sessionId, map);
    }
    return map;
  }

  function getConvEditedMap(sessionId: string): Map<string, ConvEditStat> {
    let map = convEditedBySession.get(sessionId);
    if (!map) {
      map = new Map();
      convEditedBySession.set(sessionId, map);
    }
    return map;
  }

  function getChangedPaths(sessionId: string): Set<string> {
    let set = changedPathsBySession.get(sessionId);
    if (!set) {
      set = new Set();
      changedPathsBySession.set(sessionId, set);
    }
    return set;
  }

  function getConflictNotes(sessionId: string): ConflictNote[] {
    let list = conflictNotesBySession.get(sessionId);
    if (!list) {
      list = [];
      conflictNotesBySession.set(sessionId, list);
    }
    return list;
  }

  function hasDraft(sessionId: string, path: string): boolean {
    return draftsBySession.get(sessionId)?.has(path) ?? false;
  }

  function getDraft(sessionId: string, path: string): string | null {
    return draftsBySession.get(sessionId)?.get(path)?.content ?? null;
  }

  function scanMessagesForEdits(sessionId: string, messages: ReadonlyArray<HistMessage>): void {
    const map = getConvEditedMap(sessionId);
    for (const m of messages) {
      if (!m.parts) continue;
      for (const part of m.parts) {
        if (part.kind === "file_edit") {
          map.set(part.path, { added: part.added, removed: part.removed });
        }
      }
    }
  }

  function syncConvEditsFromHistory(sessionId: string): void {
    const msgs = options.getHistoryMessages?.();
    if (msgs && msgs.length > 0) {
      scanMessagesForEdits(sessionId, msgs);
    }
  }

  function collectTouchedPaths(sessionId: string): Set<string> {
    const touched = new Set<string>();
    const conv = convEditedBySession.get(sessionId);
    if (conv) {
      for (const p of conv.keys()) touched.add(p);
    }
    const changed = changedPathsBySession.get(sessionId);
    if (changed) {
      for (const p of changed) touched.add(p);
    }
    const drafts = draftsBySession.get(sessionId);
    if (drafts) {
      for (const p of drafts.keys()) touched.add(p);
    }
    return touched;
  }

  function hasTouchedDescendant(dirPath: string, touched: Set<string>): boolean {
    const prefix = `${dirPath}/`;
    for (const p of touched) {
      if (p.startsWith(prefix)) return true;
    }
    return false;
  }

  // ---------- スレッドへの衝突解決 1 行記録 ----------
  function formatConflictNote(note: ConflictNote): string {
    const key: Key =
      note.resolution === "overwrite"
        ? "files.conflictResultOverwrite"
        : note.resolution === "reload"
          ? "files.conflictResultReload"
          : "files.conflictResultCancel";
    return formatTemplate(msg(key), { path: note.path });
  }

  function ensureThreadInner(): HTMLElement {
    let inner = threadEl.querySelector<HTMLElement>(".thread-inner");
    if (!inner) {
      threadEl.style.display = "block";
      inner = document.createElement("div");
      inner.className = "thread-inner";
      threadEl.replaceChildren(inner);
    }
    return inner;
  }

  function buildConflictNoteEl(sessionId: string, note: ConflictNote, index: number): HTMLElement {
    const el = document.createElement("div");
    el.className = "file-conflict-note";
    el.setAttribute("role", "status");
    el.dataset.fileConflictNote = "1";
    el.dataset.sessionId = sessionId;
    el.dataset.noteIndex = String(index);
    el.dataset.path = note.path;
    el.dataset.resolution = note.resolution;
    el.textContent = formatConflictNote(note);
    return el;
  }

  function syncConflictNotesInThread(): void {
    if (disposed || isRemountingNotes) return;
    if (threadEl.firstElementChild?.classList.contains("loader")) return;

    isRemountingNotes = true;
    try {
      const existingEls = Array.from(
        threadEl.querySelectorAll<HTMLElement>('[data-file-conflict-note="1"]'),
      );
      if (!activeSessionId) {
        for (const el of existingEls) el.remove();
        return;
      }

      const notes = conflictNotesBySession.get(activeSessionId) ?? [];
      for (const el of existingEls) {
        if (el.dataset.sessionId !== activeSessionId) {
          el.remove();
        }
      }

      if (notes.length === 0) return;
      const inner = ensureThreadInner();

      const mountedByIdx = new Map<number, HTMLElement>();
      for (const el of Array.from(
        inner.querySelectorAll<HTMLElement>('[data-file-conflict-note="1"]'),
      )) {
        const idx = Number(el.dataset.noteIndex);
        if (Number.isInteger(idx) && el.dataset.sessionId === activeSessionId) {
          mountedByIdx.set(idx, el);
        } else {
          el.remove();
        }
      }

      for (let i = 0; i < notes.length; i += 1) {
        const note = notes[i];
        const existing = mountedByIdx.get(i);
        if (existing) {
          existing.textContent = formatConflictNote(note);
        } else {
          inner.appendChild(buildConflictNoteEl(activeSessionId, note, i));
        }
      }
    } finally {
      isRemountingNotes = false;
    }
  }

  function recordConflictNote(
    sessionId: string,
    path: string,
    resolution: ConflictResolution,
  ): void {
    const list = getConflictNotes(sessionId);
    list.push({ path, resolution });
    if (sessionId === activeSessionId) {
      syncConflictNotesInThread();
    }
  }

  // ---------- SCR-011 ツリー描画 ----------
  function renderOfflineNote(): void {
    filesBodyEl.removeAttribute("aria-busy");
    const note = document.createElement("div");
    note.className = "files-note";
    note.textContent = msg("files.offline");
    filesBodyEl.replaceChildren(note);
  }

  function renderTree(): void {
    if (disposed) return;
    if (!activeSessionId) {
      filesBodyEl.removeAttribute("aria-busy");
      filesBodyEl.replaceChildren();
      return;
    }

    const sessionId = activeSessionId;
    const cache = getDirCache(sessionId);
    const rootEntries = cache.get("");

    if (!rootEntries) {
      if (!currentConnected()) {
        renderOfflineNote();
        return;
      }
      filesBodyEl.setAttribute("aria-busy", "true");
      filesBodyEl.replaceChildren(createSkeletonTree());
      return;
    }

    filesBodyEl.removeAttribute("aria-busy");

    if (rootEntries.length === 0) {
      const note = document.createElement("div");
      note.className = "files-note";
      note.textContent = msg("files.empty");
      filesBodyEl.replaceChildren(note);
      return;
    }

    const openDirs = getOpenDirs(sessionId);
    const drafts = draftsBySession.get(sessionId);
    const convEdited = convEditedBySession.get(sessionId);
    const changedPaths = changedPathsBySession.get(sessionId);
    const touched = collectTouchedPaths(sessionId);

    const tree = document.createElement("div");
    tree.className = "ftree";

    const walk = (dirPath: string, depth: number): void => {
      const entries = cache.get(dirPath);
      if (!entries) return;
      const sorted = [...entries].sort((a, b) => {
        if (a.kind !== b.kind) return a.kind === "dir" ? -1 : 1;
        return a.name.localeCompare(b.name);
      });

      for (const entry of sorted) {
        const fullPath = dirPath ? `${dirPath}/${entry.name}` : entry.name;
        const btn = document.createElement("button");
        btn.type = "button";

        if (entry.kind === "dir") {
          const isOpen = openDirs.has(fullPath);
          btn.className = isOpen ? "fnode open" : "fnode";
          btn.dataset.dir = fullPath;
          btn.setAttribute("aria-expanded", String(isOpen));
          btn.style.paddingLeft = `${8 + depth * 14}px`;
          btn.appendChild(iconChev());
          btn.appendChild(iconFolder());

          const fname = document.createElement("span");
          fname.className = "fname";
          fname.textContent = entry.name;
          btn.appendChild(fname);

          if (!isOpen && hasTouchedDescendant(fullPath, touched)) {
            const dot = document.createElement("span");
            dot.className = "fdot";
            dot.title = msg("files.changed");
            btn.appendChild(dot);
          }

          tree.appendChild(btn);
          if (isOpen) {
            walk(fullPath, depth + 1);
          }
        } else {
          btn.className =
            openFile && openFile.sessionId === sessionId && openFile.path === fullPath
              ? "fnode active"
              : "fnode";
          btn.dataset.path = fullPath;
          btn.style.paddingLeft = `${8 + depth * 14 + 18}px`;
          btn.appendChild(iconFile());

          const fname = document.createElement("span");
          fname.className = "fname";
          fname.textContent = entry.name;
          btn.appendChild(fname);

          if (drafts?.has(fullPath)) {
            const dirty = document.createElement("span");
            dirty.className = "fdirty";
            dirty.title = msg("files.unsaved");
            dirty.textContent = "●";
            btn.appendChild(dirty);
          } else if (convEdited?.has(fullPath) || changedPaths?.has(fullPath)) {
            const mark = document.createElement("span");
            mark.className = "fmark";
            mark.title = msg("files.changed");
            mark.textContent = "M";
            btn.appendChild(mark);
          }

          tree.appendChild(btn);
        }
      }
    };

    walk("", 0);
    filesBodyEl.replaceChildren(tree);
  }

  async function fetchDir(sessionId: string, dirPath: string, force = false): Promise<void> {
    if (!currentConnected()) {
      if (sessionId === activeSessionId && !openFile && !loadingFilePath && !openFileError) {
        renderTree();
      }
      return;
    }
    const cache = getDirCache(sessionId);
    if (!force && cache.has(dirPath)) return;

    const loadKey = `${sessionId}\0${dirPath}`;
    if (loadingDirs.has(loadKey)) return;
    loadingDirs.add(loadKey);

    const reqGen = sessionGen;
    const payload: FileList = { sessionId, path: dirPath };
    try {
      const res = await transport.request<FileListResponse | null>("file.list", payload);
      if (disposed || reqGen !== sessionGen || activeSessionId !== sessionId) return;
      const entries = res && Array.isArray(res.entries) ? res.entries : [];
      cache.set(dirPath, entries);
      if (!openFile && !loadingFilePath && !openFileError) {
        renderTree();
      }
    } catch (err) {
      if (disposed || reqGen !== sessionGen || activeSessionId !== sessionId) return;
      if (dirPath === "" && !cache.has("") && !openFile && !loadingFilePath && !openFileError) {
        filesBodyEl.removeAttribute("aria-busy");
        const body = extractErrorBody(err);
        const note = document.createElement("div");
        note.className = "files-note";
        note.setAttribute("role", "alert");
        setErrorText(
          note,
          currentConnected() ? msg(errorMessageKey(body?.code)) : msg("files.offline"),
          body?.message,
        );
        filesBodyEl.replaceChildren(note);
      }
    } finally {
      loadingDirs.delete(loadKey);
    }
  }

  // ---------- SCR-012 エディタ描画 ----------
  function buildFileBar(path: string, includeMeta: boolean): {
    bar: HTMLElement;
    dirtyEl: HTMLElement | null;
    statEl: HTMLElement | null;
  } {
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
    pathSpan.title = path;
    const bdi = document.createElement("bdi");
    bdi.textContent = path;
    pathSpan.appendChild(bdi);
    bar.appendChild(pathSpan);

    let dirtyEl: HTMLElement | null = null;
    let statEl: HTMLElement | null = null;
    if (includeMeta) {
      dirtyEl = document.createElement("span");
      dirtyEl.className = "fview-dirty";
      dirtyEl.title = msg("files.unsaved");
      dirtyEl.textContent = "●";
      dirtyEl.hidden = true;
      bar.appendChild(dirtyEl);

      statEl = document.createElement("span");
      statEl.className = "fview-stat";
      bar.appendChild(statEl);
    }

    return { bar, dirtyEl, statEl };
  }

  function renderStatInto(
    statEl: HTMLElement,
    stat: { add: number; del: number } | null,
    lineCount: number,
  ): void {
    statEl.replaceChildren();
    if (stat) {
      const addSpan = document.createElement("span");
      addSpan.className = "add";
      addSpan.textContent = `+${stat.add}`;
      const delSpan = document.createElement("span");
      delSpan.className = "del";
      delSpan.textContent = `−${stat.del}`;
      statEl.append(addSpan, delSpan);
      return;
    }
    const linesSpan = document.createElement("span");
    linesSpan.className = "lines";
    linesSpan.textContent = formatTemplate(msg("files.lines"), { n: String(lineCount) });
    statEl.appendChild(linesSpan);
  }

  function refreshEditorView(ta: HTMLTextAreaElement): void {
    if (!openFile) return;
    const value = ta.value;
    const dirty = value !== openFile.baseContent;
    const diff = dirty ? lineDiff(openFile.baseContent, value) : null;
    const lineCount = value.split("\n").length;

    const gutter = ta.previousElementSibling;
    if (gutter && gutter.classList.contains("ed-gutter")) {
      const frag = document.createDocumentFragment();
      for (let i = 1; i <= lineCount; i += 1) {
        const div = document.createElement("div");
        if (diff?.added.has(i)) {
          div.className = "added";
        }
        div.textContent = String(i);
        frag.appendChild(div);
      }
      gutter.replaceChildren(frag);
    }

    ta.style.height = "0";
    if (ta.scrollHeight > 0) {
      ta.style.height = `${ta.scrollHeight + (ta.offsetHeight - ta.clientHeight)}px`;
    }

    const dirtyEl = filesBodyEl.querySelector<HTMLElement>(".fview-dirty");
    if (dirtyEl) {
      dirtyEl.hidden = !dirty;
      dirtyEl.title = msg("files.unsaved");
    }

    const statEl = filesBodyEl.querySelector<HTMLElement>(".fview-stat");
    if (statEl) {
      if (diff) {
        renderStatInto(statEl, { add: diff.add, del: diff.del }, lineCount);
      } else {
        const convStat = convEditedBySession.get(openFile.sessionId)?.get(openFile.path);
        renderStatInto(
          statEl,
          convStat ? { add: convStat.added, del: convStat.removed } : null,
          lineCount,
        );
      }
    }
  }

  function setEditorError(text: string | null, rawMessage?: string | null): void {
    const errEl = filesBodyEl.querySelector<HTMLElement>(".fview-error");
    if (!errEl) return;
    if (!text) {
      errEl.hidden = true;
      errEl.textContent = "";
      errEl.removeAttribute("title");
      return;
    }
    setErrorText(errEl, text, rawMessage);
    errEl.hidden = false;
  }

  function renderFileError(path: string, errorKey: Key, rawMessage?: string | null): void {
    openFile = null;
    loadingFilePath = null;
    openFileError = { path, errorKey, rawMessage };
    filesBodyEl.removeAttribute("aria-busy");

    const { bar } = buildFileBar(path, false);
    const note = document.createElement("div");
    note.className = "files-note";
    note.setAttribute("role", "alert");
    setErrorText(note, msg(errorKey), rawMessage);
    filesBodyEl.replaceChildren(bar, note);
  }

  function renderFileLoading(path: string): void {
    filesBodyEl.setAttribute("aria-busy", "true");
    const { bar } = buildFileBar(path, false);
    filesBodyEl.replaceChildren(bar, createSkeletonCode());
  }

  function renderEditor(state: OpenFileState, displayContent: string): void {
    openFile = state;
    loadingFilePath = null;
    openFileError = null;
    filesBodyEl.removeAttribute("aria-busy");

    const { bar } = buildFileBar(state.path, true);

    const errBanner = document.createElement("div");
    errBanner.className = "fview-error";
    errBanner.setAttribute("role", "alert");
    errBanner.hidden = true;

    const editorWrap = document.createElement("div");
    editorWrap.className = "editor";

    const gutter = document.createElement("div");
    gutter.className = "ed-gutter";
    gutter.setAttribute("aria-hidden", "true");

    const ta = document.createElement("textarea");
    ta.className = "ed-text";
    ta.spellcheck = false;
    ta.setAttribute("autocapitalize", "off");
    ta.setAttribute("autocomplete", "off");
    ta.setAttribute("wrap", "off");
    ta.setAttribute("aria-label", state.path);
    // ファイル内容は常に文字列として textarea.value に設定する（HTML 解釈させない）
    ta.value = displayContent;

    editorWrap.append(gutter, ta);
    filesBodyEl.replaceChildren(bar, errBanner, editorWrap);
    filesBodyEl.scrollTop = 0;

    refreshEditorView(ta);
  }

  function handleEditorInput(ta: HTMLTextAreaElement): void {
    if (!openFile) return;
    const { sessionId, path, baseRev, baseContent } = openFile;
    const drafts = getDraftMap(sessionId);
    if (ta.value === baseContent) {
      drafts.delete(path);
    } else {
      drafts.set(path, {
        content: ta.value,
        baseRev,
        baseContent,
      });
    }
    setEditorError(null);
    refreshEditorView(ta);
  }

  async function openFileByPath(path: string): Promise<void> {
    if (disposed || !activeSessionId) return;
    const sessionId = activeSessionId;
    options.setFilesOpen(true);

    // 未保存の下書きがある場合は下書きと元の baseRev をそのまま復元する
    const existingDraft = draftsBySession.get(sessionId)?.get(path);
    if (existingDraft) {
      fileReadGen += 1;
      renderEditor(
        {
          sessionId,
          path,
          baseRev: existingDraft.baseRev,
          baseContent: existingDraft.baseContent,
        },
        existingDraft.content,
      );
      return;
    }

    if (!currentConnected()) {
      renderFileError(path, "files.offline");
      return;
    }

    const myReadGen = ++fileReadGen;
    const mySessionGen = sessionGen;
    loadingFilePath = path;
    openFile = null;
    openFileError = null;
    renderFileLoading(path);

    const payload: FileRead = { sessionId, path };
    try {
      const res = await transport.request<FileReadResponse>("file.read", payload);
      if (disposed || myReadGen !== fileReadGen || mySessionGen !== sessionGen) return;

      if (isBinaryOrTooLarge(res.content)) {
        renderFileError(path, "files.cannotOpen");
        return;
      }

      // 読込完了直前に下書きが作られていた場合は上書きしない
      const lateDraft = draftsBySession.get(sessionId)?.get(path);
      if (lateDraft) {
        renderEditor(
          {
            sessionId,
            path,
            baseRev: lateDraft.baseRev,
            baseContent: lateDraft.baseContent,
          },
          lateDraft.content,
        );
        return;
      }

      renderEditor(
        {
          sessionId,
          path: res.path || path,
          baseRev: res.rev,
          baseContent: res.content,
        },
        res.content,
      );
    } catch (err) {
      if (disposed || myReadGen !== fileReadGen || mySessionGen !== sessionGen) return;
      const body = extractErrorBody(err);
      if (body?.code === "INVALID_PARAM") {
        renderFileError(path, "files.cannotOpen", body.message);
      } else {
        renderFileError(
          path,
          currentConnected() ? errorMessageKey(body?.code) : "files.offline",
          body?.message,
        );
      }
    }
  }

  async function autoReloadOpenFile(sessionId: string, path: string): Promise<void> {
    if (disposed || !currentConnected()) return;
    if (!openFile || openFile.sessionId !== sessionId || openFile.path !== path) return;
    if (hasDraft(sessionId, path)) return;

    const myReadGen = ++fileReadGen;
    const mySessionGen = sessionGen;
    const payload: FileRead = { sessionId, path };
    try {
      const res = await transport.request<FileReadResponse>("file.read", payload);
      if (disposed || myReadGen !== fileReadGen || mySessionGen !== sessionGen) return;
      if (!openFile || openFile.sessionId !== sessionId || openFile.path !== path) return;
      // 再読込中にユーザーが編集を始めていた場合は上書きしない
      if (hasDraft(sessionId, path)) return;

      if (isBinaryOrTooLarge(res.content)) {
        renderFileError(path, "files.cannotOpen");
        return;
      }

      openFile = {
        sessionId,
        path: res.path || path,
        baseRev: res.rev,
        baseContent: res.content,
      };
      const ta = filesBodyEl.querySelector<HTMLTextAreaElement>(".ed-text");
      if (ta) {
        ta.value = res.content;
        refreshEditorView(ta);
      } else {
        renderEditor(openFile, res.content);
      }
    } catch {
      // 自動再読込失敗時は現在の表示を壊さない
    }
  }

  // ---------- SCR-013 衝突確認モーダル ----------
  function applyConflictModalI18n(): void {
    conflictDom.titleEl.textContent = msg("files.conflictTitle");
    conflictDom.closeBtn.setAttribute("aria-label", msg("common.close"));
    conflictDom.descEl.textContent = msg("files.conflictDesc");
    conflictDom.overwriteBtn.textContent = msg("files.conflictOverwrite");
    conflictDom.reloadBtn.textContent = msg("files.conflictReload");
    conflictDom.cancelBtn.textContent = msg("common.cancel");
  }

  function setConflictModalBusy(busy: boolean): void {
    conflictDom.overwriteBtn.disabled = busy;
    conflictDom.reloadBtn.disabled = busy;
    conflictDom.cancelBtn.disabled = busy;
    conflictDom.closeBtn.disabled = busy;
  }

  function openConflictModal(conflict: PendingConflict): void {
    pendingConflict = conflict;
    conflictOpener =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    applyConflictModalI18n();
    conflictDom.pathEl.textContent = conflict.path;
    conflictDom.errorEl.hidden = true;
    conflictDom.errorEl.textContent = "";
    conflictDom.errorEl.removeAttribute("title");
    setConflictModalBusy(false);
    conflictDom.overlay.classList.add("open");
    conflictDom.overwriteBtn.focus();
  }

  function closeConflictModal(restoreFocus = true): void {
    pendingConflict = null;
    conflictDom.overlay.classList.remove("open");
    setConflictModalBusy(false);
    if (restoreFocus) {
      const opener = conflictOpener;
      conflictOpener = null;
      if (opener && opener.isConnected) {
        opener.focus();
      } else {
        filesBodyEl.querySelector<HTMLTextAreaElement>(".ed-text")?.focus();
      }
    } else {
      conflictOpener = null;
    }
  }

  function resolveSaveRev(res: unknown, savedContent: string): string {
    if (
      res &&
      typeof res === "object" &&
      "rev" in res &&
      typeof (res as { rev?: unknown }).rev === "string" &&
      (res as { rev: string }).rev.length > 0
    ) {
      return (res as { rev: string }).rev;
    }
    return sha256Hex(savedContent);
  }

  function commitSavedState(
    sessionId: string,
    path: string,
    savedContent: string,
    nextRev: string,
  ): void {
    getChangedPaths(sessionId).add(path);
    const drafts = getDraftMap(sessionId);
    const ta =
      openFile && openFile.sessionId === sessionId && openFile.path === path
        ? filesBodyEl.querySelector<HTMLTextAreaElement>(".ed-text")
        : null;
    const latestValue = ta ? ta.value : drafts.get(path)?.content ?? savedContent;

    if (openFile && openFile.sessionId === sessionId && openFile.path === path) {
      openFile = {
        sessionId,
        path,
        baseRev: nextRev,
        baseContent: savedContent,
      };
    }

    if (latestValue === savedContent) {
      drafts.delete(path);
    } else {
      // 保存の通信中にユーザーがさらに書き足した場合は新しい baseRev で下書きを残す
      drafts.set(path, {
        content: latestValue,
        baseRev: nextRev,
        baseContent: savedContent,
      });
    }

    if (ta) {
      setEditorError(null);
      refreshEditorView(ta);
    } else if (!openFile && activeSessionId === sessionId) {
      renderTree();
    }
  }

  async function handleConflictOverwrite(): Promise<void> {
    if (!pendingConflict || pendingConflict.busy) return;
    const conflict = pendingConflict;
    conflict.busy = true;
    setConflictModalBusy(true);
    conflictDom.errorEl.hidden = true;
    conflictDom.errorEl.textContent = "";

    const payload: FileSave = {
      sessionId: conflict.sessionId,
      path: conflict.path,
      baseRev: conflict.currentRev,
      content: conflict.draftContent,
    };

    try {
      const res = await transport.request<unknown>("file.save", payload);
      if (disposed || pendingConflict !== conflict) return;
      const nextRev = resolveSaveRev(res, conflict.draftContent);
      commitSavedState(conflict.sessionId, conflict.path, conflict.draftContent, nextRev);
      closeConflictModal(true);
      recordConflictNote(conflict.sessionId, conflict.path, "overwrite");
    } catch (err) {
      if (disposed || pendingConflict !== conflict) return;
      conflict.busy = false;
      setConflictModalBusy(false);
      const body = extractErrorBody(err);
      if (body?.code === "FILE_CONFLICT" && isFileConflictDetails(body.details)) {
        conflict.currentRev = body.details.currentRev;
        conflict.currentContent = body.details.currentContent;
        setErrorText(conflictDom.errorEl, msg("error.fileConflict"), body.message);
      } else {
        setErrorText(
          conflictDom.errorEl,
          body ? msg(errorMessageKey(body.code)) : msg("files.saveFailed"),
          body?.message,
        );
      }
      conflictDom.errorEl.hidden = false;
    }
  }

  function handleConflictReload(): void {
    if (!pendingConflict || pendingConflict.busy) return;
    const { sessionId, path, currentRev, currentContent } = pendingConflict;
    getDraftMap(sessionId).delete(path);
    getChangedPaths(sessionId).add(path);

    if (openFile && openFile.sessionId === sessionId && openFile.path === path) {
      openFile = {
        sessionId,
        path,
        baseRev: currentRev,
        baseContent: currentContent,
      };
      const ta = filesBodyEl.querySelector<HTMLTextAreaElement>(".ed-text");
      if (ta) {
        ta.value = currentContent;
        setEditorError(null);
        refreshEditorView(ta);
      } else {
        renderEditor(openFile, currentContent);
      }
    }

    closeConflictModal(true);
    recordConflictNote(sessionId, path, "reload");
  }

  function handleConflictCancel(): void {
    if (!pendingConflict || pendingConflict.busy) return;
    const { sessionId, path } = pendingConflict;
    closeConflictModal(true);
    recordConflictNote(sessionId, path, "cancel");
  }

  conflictDom.overwriteBtn.addEventListener(
    "click",
    () => {
      void handleConflictOverwrite();
    },
    { signal },
  );
  conflictDom.reloadBtn.addEventListener("click", () => handleConflictReload(), { signal });
  conflictDom.cancelBtn.addEventListener("click", () => handleConflictCancel(), { signal });
  conflictDom.closeBtn.addEventListener("click", () => handleConflictCancel(), { signal });
  conflictDom.overlay.addEventListener(
    "click",
    (e: MouseEvent) => {
      if (e.target === conflictDom.overlay) {
        handleConflictCancel();
      }
    },
    { signal },
  );

  // ---------- 保存（Ctrl+S） ----------
  async function saveCurrentFile(): Promise<boolean> {
    if (disposed || !openFile || saveInFlight || pendingConflict) return false;
    const { sessionId, path, baseRev, baseContent } = openFile;
    const ta = filesBodyEl.querySelector<HTMLTextAreaElement>(".ed-text");
    const content = ta ? ta.value : draftsBySession.get(sessionId)?.get(path)?.content;
    if (content === undefined || content === baseContent) {
      return false;
    }

    if (!currentConnected()) {
      setEditorError(msg("files.offline"));
      return false;
    }

    saveInFlight = true;
    const payload: FileSave = { sessionId, path, baseRev, content };
    try {
      const res = await transport.request<unknown>("file.save", payload);
      if (disposed) return false;
      const nextRev = resolveSaveRev(res, content);
      commitSavedState(sessionId, path, content, nextRev);
      return true;
    } catch (err) {
      if (disposed) return false;
      const body = extractErrorBody(err);
      if (body?.code === "FILE_CONFLICT" && isFileConflictDetails(body.details)) {
        openConflictModal({
          sessionId,
          path,
          draftContent: content,
          currentRev: body.details.currentRev,
          currentContent: body.details.currentContent,
          busy: false,
        });
        return false;
      }
      setEditorError(
        body ? msg(errorMessageKey(body.code)) : msg("files.saveFailed"),
        body?.message,
      );
      return false;
    } finally {
      saveInFlight = false;
    }
  }

  function backToTree(): void {
    fileReadGen += 1;
    openFile = null;
    loadingFilePath = null;
    openFileError = null;
    if (activeSessionId && !getDirCache(activeSessionId).has("") && currentConnected()) {
      void fetchDir(activeSessionId, "");
    }
    renderTree();
  }

  // ---------- イベント処理 ----------
  function handleEnvelope(env: Envelope): void {
    if (disposed) return;

    if (env.type === "file.changed" && !env.error && isFileChangedData(env.data)) {
      const { sessionId, changes } = env.data;
      const changedSet = getChangedPaths(sessionId);
      const dirCache = getDirCache(sessionId);
      const dirsToRefresh = new Set<string>();

      const openDirs = getOpenDirs(sessionId);
      const isViewingTree =
        sessionId === activeSessionId && !openFile && !loadingFilePath && !openFileError;

      for (const change of changes) {
        if (!change || typeof change.path !== "string") continue;
        changedSet.add(change.path);
        const parent = parentDirOf(change.path);
        const candidates = dirCache.has(parent)
          ? [parent]
          : ancestorDirsOf(change.path).filter((anc) => dirCache.has(anc));
        for (const dir of candidates) {
          if (isViewingTree && (dir === "" || openDirs.has(dir))) {
            // 開いている階層はスケルトン点滅を避けるため既存表示を保ったまま裏で再取得する
            dirsToRefresh.add(dir);
          } else {
            dirCache.delete(dir);
          }
        }
      }

      if (sessionId === activeSessionId) {
        if (openFile && openFile.sessionId === sessionId) {
          const hit = changes.find((c) => c && c.path === openFile?.path);
          if (hit && !hasDraft(sessionId, openFile.path) && hit.rev !== openFile.baseRev) {
            void autoReloadOpenFile(sessionId, openFile.path);
          }
        } else if (isViewingTree) {
          renderTree();
          for (const d of dirsToRefresh) {
            void fetchDir(sessionId, d, true);
          }
        }
      }
      return;
    }

    if (env.type === "chat.chunk" && !env.error && isChatChunkData(env.data)) {
      const { sessionId, part } = env.data;
      if (part.kind === "file_edit") {
        getConvEditedMap(sessionId).set(part.path, {
          added: part.added,
          removed: part.removed,
        });
        if (sessionId === activeSessionId) {
          if (openFile && openFile.path === part.path) {
            const ta = filesBodyEl.querySelector<HTMLTextAreaElement>(".ed-text");
            if (ta) refreshEditorView(ta);
          } else if (!openFile && !loadingFilePath && !openFileError) {
            renderTree();
          }
        }
      }
      return;
    }

    if (
      (env.type === "hist.load" || env.type === "hist.more") &&
      !env.error &&
      isHistLoadData(env.data) &&
      activeSessionId
    ) {
      scanMessagesForEdits(activeSessionId, env.data.messages);
      if (!openFile && !loadingFilePath && !openFileError) {
        renderTree();
      } else if (openFile) {
        const ta = filesBodyEl.querySelector<HTMLTextAreaElement>(".ed-text");
        if (ta) refreshEditorView(ta);
      }
      return;
    }

    if (env.error?.code === "SEQ_TOO_OLD" && activeSessionId && currentConnected()) {
      const sid = activeSessionId;
      if (openFile && openFile.sessionId === sid) {
        if (!hasDraft(sid, openFile.path)) {
          void autoReloadOpenFile(sid, openFile.path);
        }
      } else if (!loadingFilePath && !openFileError) {
        const dirCache = getDirCache(sid);
        dirCache.clear();
        void fetchDir(sid, "", true);
        for (const d of getOpenDirs(sid)) {
          void fetchDir(sid, d, true);
        }
      }
    }
  }

  const unsubTransport = transport.onMessage((env) => {
    handleEnvelope(env);
  });

  filesBodyEl.addEventListener(
    "click",
    (e: MouseEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button");
      if (!btn) return;
      if (btn.dataset.act === "back") {
        backToTree();
        return;
      }
      if (btn.dataset.dir && activeSessionId) {
        const dirPath = btn.dataset.dir;
        const openDirs = getOpenDirs(activeSessionId);
        if (openDirs.has(dirPath)) {
          openDirs.delete(dirPath);
          renderTree();
        } else {
          openDirs.add(dirPath);
          renderTree();
          void fetchDir(activeSessionId, dirPath);
        }
        return;
      }
      if (btn.dataset.path) {
        void openFileByPath(btn.dataset.path);
      }
    },
    { signal },
  );

  filesBodyEl.addEventListener(
    "input",
    (e: Event) => {
      const target = e.target as HTMLElement | null;
      if (!target || !target.classList.contains("ed-text")) return;
      handleEditorInput(target as HTMLTextAreaElement);
    },
    { signal },
  );

  filesBodyEl.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (!target || !target.classList.contains("ed-text")) return;
      if (
        e.key === "Tab" &&
        !e.isComposing &&
        !e.ctrlKey &&
        !e.metaKey &&
        !e.altKey
      ) {
        e.preventDefault();
        const ta = target as HTMLTextAreaElement;
        const res = applyTabIndent(
          ta.value,
          ta.selectionStart ?? 0,
          ta.selectionEnd ?? 0,
          e.shiftKey,
        );
        ta.value = res.value;
        ta.setSelectionRange(res.selectionStart, res.selectionEnd);
        handleEditorInput(ta);
      }
    },
    { signal },
  );

  // 会話スレッド中の未結線 .diff-file[data-file] からも右ペインに開けるようにする
  threadEl.addEventListener(
    "click",
    (e: MouseEvent) => {
      const fileBtn = (e.target as HTMLElement | null)?.closest<HTMLElement>(
        ".diff-file[data-file]",
      );
      if (!fileBtn || !fileBtn.dataset.file) return;
      if (fileBtn.dataset.fileBound === "1") return;
      void openFileByPath(fileBtn.dataset.file);
    },
    { signal },
  );

  // グローバルキー：Ctrl+S / Cmd+S 保存、衝突モーダルの Escape 閉じ
  document.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.key === "Escape" && pendingConflict) {
        e.preventDefault();
        e.stopPropagation();
        handleConflictCancel();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && !e.shiftKey && !e.altKey && e.key.toLowerCase() === "s") {
        e.preventDefault();
        if (options.isFilesOpen() && openFile && !pendingConflict) {
          void saveCurrentFile();
        }
      }
    },
    { signal },
  );

  const threadObserver = new MutationObserver(() => {
    syncConflictNotesInThread();
  });
  threadObserver.observe(threadEl, { childList: true });

  applyConflictModalI18n();

  return {
    hasUnsaved() {
      if (pendingConflict) return true;
      for (const drafts of draftsBySession.values()) {
        if (drafts.size > 0) return true;
      }
      return false;
    },
    setSession(sessionId: string | null) {
      sessionGen += 1;
      fileReadGen += 1;
      activeSessionId = sessionId;
      openFile = null;
      loadingFilePath = null;
      openFileError = null;
      if (pendingConflict) {
        closeConflictModal(false);
      }
      if (!sessionId) {
        renderTree();
        syncConflictNotesInThread();
        return;
      }
      syncConvEditsFromHistory(sessionId);
      renderTree();
      if (!getDirCache(sessionId).has("")) {
        void fetchDir(sessionId, "");
      }
      syncConflictNotesInThread();
    },

    openFile: openFileByPath,
    saveCurrentFile,
    backToTree,

    setLang(nextLang: Lang) {
      explicitLang = nextLang;
      applyConflictModalI18n();
      syncConflictNotesInThread();
      if (openFile) {
        const backSpan = filesBodyEl.querySelector<HTMLElement>(".fview-back span");
        if (backSpan) backSpan.textContent = msg("files.backToList");
        const ta = filesBodyEl.querySelector<HTMLTextAreaElement>(".ed-text");
        if (ta) refreshEditorView(ta);
      } else if (openFileError) {
        renderFileError(openFileError.path, openFileError.errorKey, openFileError.rawMessage);
      } else if (loadingFilePath) {
        renderFileLoading(loadingFilePath);
      } else {
        renderTree();
      }
    },

    setConnected(nextConnected: boolean) {
      const prev = connected;
      connected = nextConnected;
      if (nextConnected && !prev && activeSessionId) {
        if (!openFile && !loadingFilePath && !getDirCache(activeSessionId).has("")) {
          renderTree();
          void fetchDir(activeSessionId, "");
        }
      } else if (!nextConnected && activeSessionId && !openFile && !getDirCache(activeSessionId).has("")) {
        renderOfflineNote();
      }
    },

    handleEnvelope,
    hasDraft,
    getDraft,
    getOpenFilePath: () => openFile?.path ?? null,

    destroy() {
      if (disposed) return;
      disposed = true;
      ac.abort();
      unsubTransport();
      threadObserver.disconnect();
      if (pendingConflict) {
        closeConflictModal(false);
      }
      if (conflictDom.owned) {
        conflictDom.overlay.remove();
      }
    },
  };
}
