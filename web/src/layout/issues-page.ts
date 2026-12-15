import {
  extractErrorBody,
  formatTemplate,
  iconComment,
  iconIssue,
  iconPull,
  ISSUES_STORAGE_KEY,
  type Key,
  type Lang,
  setErrorText,
} from "../core";
import { createMarkdown } from "../markdown";
import type {
  IssueGetResponse,
  IssueKind,
  IssueLabel,
  IssueState,
  IssueSummary,
  RepoInfo,
} from "../protocol.gen";
import { getEl } from "./dom";
import { pullMetaEl, pullSectionsEl } from "./pull-view";
import type { UiClient } from "./types";

/**
 * SCR-018 Issue のページ：チャットの場所に出し、登録したリポジトリの GitHub の Issue とプルリクエストを
 * 種類・リポジトリ・状態・自分のアサイン（Issue だけ）で絞って読む（左に一覧、右に詳細）。
 * Issue の詳細ではコメントと担当の変更ができ、見出しの「起票」で Issue を作れる。プルリクエストは読むだけ。
 * 本文とコメントは AI の本文と同じ部品（`createMarkdown`）で描き、HTML としては扱わない。
 * 絞り込みを変えた・閉じたあとに届いた古い応答は世代番号で捨てる。
 * 入力欄は描き直しても消えないよう一度だけ作って付け直す。
 */

/** GitHub の担当者の上限 */
const MAX_ASSIGNEES = 10;

export interface IssuesPage {
  /** ページを出す。repoId を渡すとそのリポジトリに絞る（null ならすべて、省略なら前の絞り込み） */
  open(repoId?: string | null): void;
  close(): void;
  isOpen(): boolean;
  /** 詳細（いずれかの Issue）を選んでいるか */
  hasDetail(): boolean;
  /** 選択を外して一覧に戻す */
  closeDetail(): void;
  setConnected(connected: boolean): void;
  /** リポジトリの一覧が変わったとき（絞り込みの選択肢を作り直す） */
  setRepos(repos: ReadonlyArray<RepoInfo>): void;
  applyI18n(): void;
}

export interface IssuesPageOptions {
  signal: AbortSignal;
  client: UiClient;
  msg: (key: Key) => string;
  getLang: () => Lang;
  isConnected: () => boolean;
  /** 開いた・閉じたとき（レールの表示を合わせる） */
  onToggle?: (open: boolean) => void;
}

export interface IssueFilters {
  kind: IssueKind;
  /** null ならすべてのリポジトリ */
  repoId: string | null;
  state: IssueState;
  mine: boolean;
}

interface LoadError {
  text: string;
  raw: string | null;
}

/** 本文の入力欄と送るボタン（描き直しても入力が消えないよう一度だけ作る） */
interface Composer {
  root: HTMLElement;
  textarea: HTMLTextAreaElement;
  submit: HTMLButtonElement;
  error: HTMLElement;
  actions: HTMLElement;
}

function createComposer(rootTag: "div" | "section" | "form", cls: string, action: string): Composer {
  const root = document.createElement(rootTag);
  root.className = cls;
  const textarea = document.createElement("textarea");
  textarea.className = "field-input issue-compose-input";
  textarea.rows = 4;
  const actions = document.createElement("div");
  actions.className = "issue-compose-actions";
  const error = document.createElement("span");
  error.className = "issue-compose-error";
  error.setAttribute("role", "alert");
  const submit = document.createElement("button");
  submit.type = "button";
  submit.className = "btn btn-primary";
  submit.dataset.action = action;
  actions.append(error, submit);
  root.append(textarea, actions);
  return { root, textarea, submit, error, actions };
}

/** GitHub のページとして開いてよい URL か（https だけ） */
export function isSafeIssueUrl(url: string): boolean {
  try {
    return new URL(url).protocol === "https:";
  } catch {
    return false;
  }
}

export function loadIssueFilters(): IssueFilters {
  const def: IssueFilters = { kind: "issue", repoId: null, state: "open", mine: false };
  try {
    const raw = localStorage.getItem(ISSUES_STORAGE_KEY);
    if (!raw) return def;
    const p = JSON.parse(raw) as Partial<IssueFilters>;
    return {
      kind: p.kind === "pull" ? "pull" : "issue",
      repoId: typeof p.repoId === "string" && p.repoId ? p.repoId : null,
      state: p.state === "closed" ? "closed" : "open",
      mine: p.mine === true,
    };
  } catch {
    return def;
  }
}

function saveIssueFilters(f: IssueFilters): void {
  try {
    localStorage.setItem(ISSUES_STORAGE_KEY, JSON.stringify(f));
  } catch {
    // ストレージ制限時は無視
  }
}

export function mountIssuesPage(options: IssuesPageOptions): IssuesPage {
  const { signal, client, msg } = options;

  const pageEl = getEl<HTMLElement>("issuesPage");
  const headingEl = getEl<HTMLElement>("issuesHeading");
  const countEl = getEl<HTMLElement>("issuesCount");
  const refreshBtn = getEl<HTMLButtonElement>("issuesRefreshBtn");
  const newBtn = getEl<HTMLButtonElement>("issuesNewBtn");
  const kindSwitch = getEl<HTMLElement>("issuesKindSwitch");
  const kindIssueBtn = getEl<HTMLButtonElement>("issuesKindIssue");
  const kindPullBtn = getEl<HTMLButtonElement>("issuesKindPull");
  const repoSelect = getEl<HTMLSelectElement>("issuesRepoSelect");
  const stateSwitch = getEl<HTMLElement>("issuesStateSwitch");
  const stateOpenBtn = getEl<HTMLButtonElement>("issuesStateOpen");
  const stateClosedBtn = getEl<HTMLButtonElement>("issuesStateClosed");
  const mineBtn = getEl<HTMLButtonElement>("issuesMineBtn");
  const listEl = getEl<HTMLElement>("issueList");
  const listStatusEl = getEl<HTMLElement>("issueListStatus");
  const moreBtn = getEl<HTMLButtonElement>("issueMoreBtn");
  const detailColEl = getEl<HTMLElement>("issueDetailCol");
  const backBtn = getEl<HTMLButtonElement>("issueBackBtn");
  const backLabelEl = getEl<HTMLElement>("issueBackLabel");
  const linkEl = getEl<HTMLAnchorElement>("issueLink");
  const detailEl = getEl<HTMLElement>("issueDetail");
  const detailStatusEl = getEl<HTMLElement>("issueDetailStatus");

  // ---------- 入力欄（一度だけ作る） ----------
  const commentForm = createComposer("div", "issue-compose", "comment");


  const createForm = createComposer("form", "issue-compose issue-create", "create");
  createForm.textarea.rows = 10;
  const createHeading = document.createElement("h2");
  createHeading.className = "issue-detail-title";
  const field = (labelEl: HTMLElement, input: HTMLElement): HTMLLabelElement => {
    const l = document.createElement("label");
    l.className = "issue-field";
    l.append(labelEl, input);
    return l;
  };
  const createRepoLabel = document.createElement("span");
  const createRepo = document.createElement("select");
  createRepo.className = "field-select";
  const createTitleLabel = document.createElement("span");
  const createTitle = document.createElement("input");
  createTitle.className = "field-input";
  createTitle.type = "text";
  createTitle.maxLength = 256;
  const createBodyLabel = document.createElement("span");
  const createCancel = document.createElement("button");
  createCancel.type = "button";
  createCancel.className = "btn btn-ghost";
  createCancel.dataset.action = "cancel-create";
  createForm.submit.type = "submit";
  createForm.actions.insertBefore(createCancel, createForm.submit);
  createForm.root.replaceChildren(
    createHeading,
    field(createRepoLabel, createRepo),
    field(createTitleLabel, createTitle),
    field(createBodyLabel, createForm.textarea),
    createForm.actions,
  );

  let open = false;
  let connected = options.isConnected();
  let repos: RepoInfo[] = [];
  const filters = loadIssueFilters();
  // 一覧
  let issues: IssueSummary[] = [];
  let totalCount: number | null = null;
  let page = 0;
  let hasMore = false;
  let listLoading = false;
  let listError: LoadError | null = null;
  let listGen = 0;
  // 詳細（null なら何も選んでいない）
  let selected: { repoId: string; number: number } | null = null;
  let detail: IssueGetResponse | null = null;
  let detailLoading = false;
  let detailError: LoadError | null = null;
  let detailGen = 0;
  // 書き込み
  let creating = false;
  let createBusy = false;
  let createError: LoadError | null = null;
  let commentBusy = false;
  let commentError: LoadError | null = null;
  /** 担当の変更（null なら閉じている。logins が null なら候補を読み込み中） */
  let assigneeEdit: {
    logins: string[] | null;
    checked: Set<string>;
    error: LoadError | null;
    saving: boolean;
  } | null = null;
  /** 差分を開いているファイル */
  const openFiles = new Set<string>();

  const readyRepos = (): RepoInfo[] => repos.filter((r) => r.status === "ready");
  const repoName = (repoId: string): string => repos.find((r) => r.repoId === repoId)?.name ?? "";

  /** 覚えていたリポジトリが消えていたら「すべて」に戻す */
  function effectiveRepoId(): string | null {
    if (filters.repoId && !readyRepos().some((r) => r.repoId === filters.repoId)) return null;
    return filters.repoId;
  }

  function toError(err: unknown, forList: boolean): LoadError {
    if (!options.isConnected()) return { text: msg("issue.offline"), raw: null };
    const body = extractErrorBody(err);
    let key: Key = "issue.loadFailed";
    if (body?.code === "NOT_FOUND") key = "issue.notFound";
    else if (body?.code === "INVALID_PARAM") {
      // INVALID_PARAM は、絞り込みから原因を決める（ホストの文言は title に出す）
      if (forList && filters.mine) key = "issue.needAuth";
      else if (forList && !effectiveRepoId()) key = "issue.noGitHubRepos";
      else key = "issue.notGitHub";
    }
    return { text: msg(key), raw: body?.message ?? null };
  }

  function toWriteError(err: unknown): LoadError {
    if (!options.isConnected()) return { text: msg("issue.offline"), raw: null };
    const body = extractErrorBody(err);
    let key: Key = "issue.writeFailed";
    if (body?.code === "INVALID_PARAM") key = "issue.writeRejected";
    else if (body?.code === "NOT_FOUND") key = "issue.writeNotFound";
    return { text: msg(key), raw: body?.message ?? null };
  }

  async function loadPage(): Promise<void> {
    if (!client.listIssues) return;
    if (!connected) {
      render();
      return;
    }
    const gen = ++listGen;
    const reqPage = page + 1;
    const repoId = effectiveRepoId();
    listLoading = true;
    listError = null;
    render();
    try {
      const res = await client.listIssues({
        repoIds: repoId ? [repoId] : [],
        kind: filters.kind,
        state: filters.state,
        assignedToMe: filters.mine && filters.kind === "issue",
        page: reqPage,
      });
      if (signal.aborted || gen !== listGen) return;
      // 続きのページは、更新でずれて前のページと重なった分を落とす
      const seen = new Set(issues.map((i) => `${i.repoId}#${i.number}`));
      issues = issues.concat(res.issues.filter((i) => !seen.has(`${i.repoId}#${i.number}`)));
      totalCount = res.totalCount;
      page = reqPage;
      hasMore = res.hasMore;
    } catch (err) {
      if (signal.aborted || gen !== listGen) return;
      listError = toError(err, true);
    } finally {
      if (gen === listGen) {
        listLoading = false;
        render();
      }
    }
  }

  async function loadDetail(): Promise<void> {
    const target = selected;
    if (!target || !client.getIssue) return;
    if (!connected) {
      render();
      return;
    }
    const gen = ++detailGen;
    detailLoading = true;
    detailError = null;
    render();
    try {
      const res = await client.getIssue({ repoId: target.repoId, number: target.number });
      if (signal.aborted || gen !== detailGen) return;
      detail = res;
    } catch (err) {
      if (signal.aborted || gen !== detailGen) return;
      detailError = toError(err, false);
    } finally {
      if (gen === detailGen) {
        detailLoading = false;
        render();
      }
    }
  }

  /** 一覧を 1 ページ目から読み直す */
  function reload(): void {
    listGen++;
    issues = [];
    totalCount = null;
    page = 0;
    hasMore = false;
    listLoading = false;
    listError = null;
    void loadPage();
  }

  function clearDetail(): void {
    detailGen++;
    selected = null;
    detail = null;
    detailLoading = false;
    detailError = null;
    creating = false;
    createError = null;
    commentError = null;
    assigneeEdit = null;
    openFiles.clear();
    commentForm.textarea.value = "";
  }

  function setFilters(patch: Partial<IssueFilters>): void {
    Object.assign(filters, patch);
    saveIssueFilters(filters);
    clearDetail();
    reload();
  }

  // ---------- 書式 ----------

  function formatDate(iso: string, withTime: boolean): string {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso;
    return d.toLocaleString(options.getLang(), {
      year: "numeric",
      month: "short",
      day: "numeric",
      ...(withTime ? { hour: "2-digit", minute: "2-digit" } : {}),
    });
  }

  /** 一覧の日付（今年なら年を省く） */
  function formatShortDate(iso: string): string {
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso;
    const thisYear = d.getFullYear() === new Date().getFullYear();
    return d.toLocaleDateString(options.getLang(), {
      ...(thisYear ? {} : { year: "numeric" }),
      month: "short",
      day: "numeric",
    });
  }

  function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls: string, text?: string): HTMLElementTagNameMap[K] {
    const e = document.createElement(tag);
    e.className = cls;
    if (text !== undefined) e.textContent = text;
    return e;
  }

  function labelsEl(labels: ReadonlyArray<IssueLabel>): HTMLElement | null {
    if (labels.length === 0) return null;
    const box = el("span", "issue-labels");
    for (const l of labels) {
      const chip = el("span", "issue-label");
      const dot = el("span", "issue-label-dot");
      // ホストが 6 桁の 16 進だけを通すが、ここでも確かめてから色に使う
      if (/^[0-9a-f]{6}$/i.test(l.color)) dot.style.background = `#${l.color}`;
      chip.append(dot, document.createTextNode(l.name));
      box.append(chip);
    }
    return box;
  }

  function assigneesEl(names: ReadonlyArray<string>): HTMLElement | null {
    if (names.length === 0) return null;
    return el("span", "issue-assignees", formatTemplate(msg("issue.assignees"), { names: names.join(", ") }));
  }

  // ---------- 描画 ----------

  function setStatus(target: HTMLElement, text: string | null, error?: LoadError | null): void {
    target.hidden = text === null && !error;
    if (error) {
      setErrorText(target, error.text, error.raw);
      target.dataset.error = "true";
    } else {
      target.textContent = text ?? "";
      target.removeAttribute("title");
      delete target.dataset.error;
    }
  }

  function renderFilters(): void {
    const current = effectiveRepoId();
    const all = document.createElement("option");
    all.value = "";
    all.textContent = msg("issue.allRepos");
    const opts = [all];
    for (const r of readyRepos()) {
      const o = document.createElement("option");
      o.value = r.repoId;
      o.textContent = r.name;
      opts.push(o);
    }
    repoSelect.replaceChildren(...opts);
    repoSelect.value = current ?? "";
    kindIssueBtn.setAttribute("aria-pressed", String(filters.kind === "issue"));
    kindPullBtn.setAttribute("aria-pressed", String(filters.kind === "pull"));
    mineBtn.hidden = filters.kind === "pull";
    newBtn.hidden = !client.createIssue;
    newBtn.disabled = !connected || readyRepos().length === 0;
    newBtn.setAttribute("aria-pressed", String(creating));
    stateOpenBtn.setAttribute("aria-pressed", String(filters.state === "open"));
    stateClosedBtn.setAttribute("aria-pressed", String(filters.state === "closed"));
    mineBtn.setAttribute("aria-pressed", String(filters.mine));
    countEl.textContent =
      totalCount !== null && !listError ? formatTemplate(msg("issue.count"), { count: String(totalCount) }) : "";
    refreshBtn.disabled = !connected || listLoading;
  }

  function renderList(): void {
    const listRepoId = effectiveRepoId();
    const rows = issues.map((issue) => {
      const item = el("div", "issue-item");
      item.setAttribute("role", "listitem");
      const row = el("button", "issue-row");
      row.type = "button";
      row.dataset.repo = issue.repoId;
      row.dataset.number = String(issue.number);
      row.dataset.state = issue.state;
      row.dataset.kind = issue.kind;
      const isSel = selected?.repoId === issue.repoId && selected.number === issue.number;
      if (isSel) row.setAttribute("aria-current", "true");
      row.append(issue.kind === "pull" ? iconPull() : iconIssue());

      const main = el("span", "issue-row-main");
      const title = el("span", "issue-row-title");
      title.append(el("span", "issue-num", `#${issue.number}`), document.createTextNode(issue.title));
      main.append(title);
      // ラベル・作成者と更新日・担当を 1 行にまとめる（狭いときだけ折り返す）
      const sub = el("span", "issue-row-sub");
      const labels = labelsEl(issue.labels);
      if (labels) sub.append(labels);
      const metaParts = [
        // リポジトリで絞っているときは、どの行も同じなので出さない
        ...(listRepoId === null ? [repoName(issue.repoId)] : []),
        issue.author,
        formatTemplate(msg("issue.updated"), { time: formatShortDate(issue.updatedAt) }),
      ].filter((p) => p !== "");
      sub.append(el("span", "issue-row-meta", metaParts.join(" · ")));
      const assignees = assigneesEl(issue.assignees);
      if (assignees) sub.append(assignees);
      main.append(sub);
      row.append(main);

      if (issue.comments > 0) {
        const c = el("span", "issue-comments");
        c.title = formatTemplate(msg("issue.commentCount"), { count: String(issue.comments) });
        c.append(iconComment(), document.createTextNode(String(issue.comments)));
        row.append(c);
      }
      item.append(row);
      return item;
    });
    listEl.replaceChildren(...rows);

    if (!connected && issues.length === 0) {
      setStatus(listStatusEl, msg("issue.offline"));
    } else if (listError) {
      setStatus(listStatusEl, null, listError);
    } else if (listLoading) {
      setStatus(listStatusEl, msg("issue.loading"));
    } else if (page > 0 && issues.length === 0 && !hasMore) {
      setStatus(listStatusEl, msg("issue.empty"));
    } else {
      setStatus(listStatusEl, null);
    }
    moreBtn.hidden = !(hasMore && !listLoading && !listError);
    moreBtn.disabled = !connected;
  }

  function post(author: string, createdAt: string, body: string): HTMLElement {
    const box = el("article", "issue-post");
    const head = el("div", "issue-post-head");
    head.append(el("strong", "", author), document.createTextNode(` · ${formatDate(createdAt, true)}`));
    box.append(head);
    if (body.trim()) {
      box.append(createMarkdown(body, { mermaid: true }));
    } else {
      box.append(el("div", "issue-empty-body", msg("issue.noBody")));
    }
    return box;
  }

  /** 担当者の行（変更のボタンと、開いているときは選ぶ欄） */
  function assigneeRowEl(names: ReadonlyArray<string>, editable: boolean): HTMLElement {
    const row = el("div", "issue-assignee-row");
    row.append(assigneesEl(names) ?? el("span", "issue-assignees", msg("issue.assigneesNone")));
    if (!editable) return row;
    if (client.setAssignees && client.listAssignable && !assigneeEdit) {
      const edit = el("button", "btn btn-ghost issue-small-btn", msg("issue.editAssignees"));
      edit.type = "button";
      edit.dataset.action = "edit-assignees";
      edit.disabled = !connected;
      row.append(edit);
    }
    if (!assigneeEdit) return row;

    const box = el("div", "issue-assignee-editor");
    const edit = assigneeEdit;
    if (edit.logins === null) {
      box.append(el("div", "issue-note", msg("issue.loading")));
    } else {
      // 今の担当者は候補に無くても（権限が変わった人など）外せるように並べる
      const all = [...new Set([...edit.logins, ...names])];
      if (all.length === 0) box.append(el("div", "issue-note", msg("issue.assignableEmpty")));
      const list = el("div", "issue-assignee-list");
      for (const login of all) {
        const label = el("label", "issue-assignee-option");
        const cb = el("input", "");
        cb.type = "checkbox";
        cb.value = login;
        cb.checked = edit.checked.has(login);
        cb.disabled = edit.saving;
        label.append(cb, document.createTextNode(login));
        list.append(label);
      }
      box.append(list);
    }
    const actions = el("div", "issue-compose-actions");
    const err = el("span", "issue-compose-error");
    err.setAttribute("role", "alert");
    if (edit.error) setErrorText(err, edit.error.text, edit.error.raw);
    else if (edit.checked.size > MAX_ASSIGNEES) err.textContent = msg("issue.assigneesLimit");
    const cancel = el("button", "btn btn-ghost", msg("issue.cancel"));
    cancel.type = "button";
    cancel.dataset.action = "cancel-assignees";
    cancel.disabled = edit.saving;
    const save = el("button", "btn btn-primary", msg(edit.saving ? "issue.sending" : "issue.saveAssignees"));
    save.type = "button";
    save.dataset.action = "save-assignees";
    save.disabled = !connected || edit.saving || edit.logins === null || edit.checked.size > MAX_ASSIGNEES;
    actions.append(err, cancel, save);
    box.append(actions);
    const wrap = el("div", "issue-assignee-wrap");
    wrap.append(row, box);
    return wrap;
  }

  function badgesEl(res: IssueGetResponse): HTMLElement[] {
    const { issue, pull } = res;
    let state: string = issue.state;
    let key: Key = issue.state === "closed" ? "issue.stateClosed" : "issue.stateOpen";
    if (pull?.merged) {
      state = "merged";
      key = "issue.stateMerged";
    }
    const badge = el("span", "issue-badge", msg(key));
    badge.dataset.state = state;
    const out = [badge];
    if (pull?.draft && !pull.merged && issue.state === "open") {
      const draft = el("span", "issue-badge", msg("issue.stateDraft"));
      draft.dataset.state = "draft";
      out.push(draft);
    }
    return out;
  }

  function syncComposer(form: Composer, busy: boolean, error: LoadError | null, submitKey: Key): void {
    form.textarea.disabled = busy;
    form.submit.textContent = msg(busy ? "issue.sending" : submitKey);
    form.submit.disabled = !connected || busy;
    if (error) setErrorText(form.error, error.text, error.raw);
    else {
      form.error.textContent = "";
      form.error.removeAttribute("title");
    }
  }

  function renderCreate(): void {
    const current = createRepo.value;
    const opts = readyRepos().map((r) => {
      const o = document.createElement("option");
      o.value = r.repoId;
      o.textContent = r.name;
      return o;
    });
    createRepo.replaceChildren(...opts);
    const keep = readyRepos().some((r) => r.repoId === current) ? current : (effectiveRepoId() ?? opts[0]?.value ?? "");
    createRepo.value = keep;
    createRepo.disabled = createBusy;
    createTitle.disabled = createBusy;
    syncComposer(createForm, createBusy, createError, "issue.submitCreate");
    createForm.submit.disabled = !connected || createBusy || !createTitle.value.trim() || !createRepo.value;
    createCancel.disabled = createBusy;
    detailEl.replaceChildren(createForm.root);
  }

  function renderDetail(): void {
    pageEl.dataset.view = selected || creating ? "detail" : "list";
    if (creating) {
      linkEl.hidden = true;
      renderCreate();
      setStatus(detailStatusEl, null);
      return;
    }
    const res = detail;
    if (!res) {
      detailEl.replaceChildren();
      linkEl.hidden = true;
    } else {
      const { issue, pull } = res;
      const title = el("h2", "issue-detail-title");
      title.append(el("span", "issue-num", `#${issue.number}`), document.createTextNode(issue.title));

      const meta = el("div", "issue-detail-meta");
      meta.append(
        ...badgesEl(res),
        el("span", "issue-detail-repo", repoName(issue.repoId)),
        el(
          "span",
          "",
          formatTemplate(msg("issue.opened"), { author: issue.author, time: formatDate(issue.createdAt, false) }),
        ),
      );
      const labels = labelsEl(issue.labels);
      if (labels) meta.append(labels);

      const parts: HTMLElement[] = [title, meta];
      if (pull) parts.push(pullMetaEl(pull, msg));
      if (pull) {
        const a = assigneesEl(issue.assignees);
        if (a) parts.push(a);
      } else {
        parts.push(assigneeRowEl(issue.assignees, true));
      }
      parts.push(post(issue.author, issue.createdAt, issue.body));
      if (pull) parts.push(...pullSectionsEl(pull, { msg, openFiles, renderBody: post }));
      for (const c of res.comments) parts.push(post(c.author, c.createdAt, c.body));
      if (res.commentsTruncated) parts.push(el("div", "issue-note", msg("issue.commentsTruncated")));
      if (!pull && client.commentIssue) {
        syncComposer(commentForm, commentBusy, commentError, "issue.commentSubmit");
        parts.push(commentForm.root);
      }
      detailEl.replaceChildren(...parts);

      if (isSafeIssueUrl(issue.url)) {
        linkEl.href = issue.url;
        linkEl.hidden = false;
      } else {
        linkEl.removeAttribute("href");
        linkEl.hidden = true;
      }
    }

    if (!selected) {
      setStatus(detailStatusEl, msg("issue.selectHint"));
    } else if (!connected && !res) {
      setStatus(detailStatusEl, msg("issue.offline"));
    } else if (detailError) {
      setStatus(detailStatusEl, null, detailError);
    } else if (detailLoading) {
      setStatus(detailStatusEl, msg("issue.loading"));
    } else {
      setStatus(detailStatusEl, null);
    }
  }

  function render(): void {
    if (!open) return;
    renderFilters();
    renderList();
    renderDetail();
  }

  function select(repoId: string, number: number): void {
    if (selected?.repoId === repoId && selected.number === number && (detail || detailLoading)) return;
    clearDetail();
    selected = { repoId, number };
    detailColEl.scrollTop = 0;
    void loadDetail();
  }

  function closeDetail(): void {
    if (!selected && !creating) return;
    clearDetail();
    render();
  }

  // ---------- 書き込み ----------

  /** 今の詳細が target のままか（送っている間に別の Issue を選んだら結果を捨てる） */
  const stillSelected = (target: { repoId: string; number: number }): boolean =>
    !signal.aborted && selected?.repoId === target.repoId && selected.number === target.number;

  /** 一覧の同じ行を書き換える */
  function patchRow(target: { repoId: string; number: number }, patch: Partial<IssueSummary>): void {
    issues = issues.map((i) => (i.repoId === target.repoId && i.number === target.number ? { ...i, ...patch } : i));
  }

  function startCreate(): void {
    if (!client.createIssue) return;
    clearDetail();
    creating = true;
    createTitle.value = "";
    createForm.textarea.value = "";
    detailColEl.scrollTop = 0;
    render();
    createTitle.focus();
  }

  async function submitCreate(): Promise<void> {
    const title = createTitle.value.trim();
    const repoId = createRepo.value;
    if (!client.createIssue || createBusy || !title || !repoId || !connected) return;
    createBusy = true;
    createError = null;
    render();
    try {
      const res = await client.createIssue({ repoId, title, body: createForm.textarea.value });
      if (signal.aborted || !creating) return;
      createBusy = false;
      clearDetail();
      // 作った Issue が一覧に出る絞り込みにして選ぶ
      const patch: Partial<IssueFilters> = {};
      if (filters.kind !== "issue") patch.kind = "issue";
      if (filters.state !== "open") patch.state = "open";
      if (filters.repoId && filters.repoId !== repoId) patch.repoId = repoId;
      if (Object.keys(patch).length > 0) {
        Object.assign(filters, patch);
        saveIssueFilters(filters);
      }
      reload();
      select(res.issue.repoId, res.issue.number);
    } catch (err) {
      if (signal.aborted || !creating) return;
      createError = toWriteError(err);
    } finally {
      createBusy = false;
      render();
    }
  }

  async function submitComment(): Promise<void> {
    const target = selected;
    const body = commentForm.textarea.value;
    if (!target || !client.commentIssue || commentBusy || !body.trim() || !connected) return;
    commentBusy = true;
    commentError = null;
    render();
    try {
      const res = await client.commentIssue({ repoId: target.repoId, number: target.number, body });
      if (!stillSelected(target)) return;
      commentForm.textarea.value = "";
      if (detail) {
        detail = {
          ...detail,
          comments: [...detail.comments, res.comment],
          issue: { ...detail.issue, comments: detail.issue.comments + 1 },
        };
        patchRow(target, { comments: detail.issue.comments });
      }
    } catch (err) {
      if (!stillSelected(target)) return;
      commentError = toWriteError(err);
    } finally {
      commentBusy = false;
      render();
    }
  }

  async function startAssigneeEdit(): Promise<void> {
    const target = selected;
    if (!target || !detail || !client.listAssignable || assigneeEdit) return;
    const edit = { logins: null as string[] | null, checked: new Set(detail.issue.assignees), error: null as LoadError | null, saving: false };
    assigneeEdit = edit;
    render();
    try {
      const res = await client.listAssignable({ repoId: target.repoId });
      if (!stillSelected(target) || assigneeEdit !== edit) return;
      edit.logins = res.logins;
    } catch (err) {
      if (!stillSelected(target) || assigneeEdit !== edit) return;
      edit.logins = [];
      edit.error = toError(err, false);
    }
    render();
  }

  async function saveAssignees(): Promise<void> {
    const target = selected;
    const edit = assigneeEdit;
    if (!target || !edit || edit.saving || !client.setAssignees || edit.checked.size > MAX_ASSIGNEES) return;
    edit.saving = true;
    edit.error = null;
    render();
    try {
      const res = await client.setAssignees({ repoId: target.repoId, number: target.number, assignees: [...edit.checked] });
      if (!stillSelected(target) || assigneeEdit !== edit) return;
      assigneeEdit = null;
      if (detail) detail = { ...detail, issue: { ...detail.issue, assignees: res.assignees } };
      patchRow(target, { assignees: res.assignees });
    } catch (err) {
      if (!stillSelected(target) || assigneeEdit !== edit) return;
      edit.error = toWriteError(err);
      edit.saving = false;
    }
    render();
  }

  // ---------- イベント ----------

  newBtn.addEventListener(
    "click",
    () => {
      if (creating) closeDetail();
      else startCreate();
    },
    { signal },
  );

  kindSwitch.addEventListener(
    "click",
    (e) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-kind]");
      const next = btn?.dataset.kind;
      if (next !== "issue" && next !== "pull") return;
      if (next === filters.kind && !listError) return;
      setFilters({ kind: next });
    },
    { signal },
  );

  detailEl.addEventListener(
    "click",
    (e) => {
      const target = e.target as HTMLElement | null;
      switch (target?.closest<HTMLButtonElement>("button[data-action]")?.dataset.action) {
        case "comment":
          void submitComment();
          break;
        case "cancel-create":
          closeDetail();
          break;
        case "edit-assignees":
          void startAssigneeEdit();
          break;
        case "cancel-assignees":
          assigneeEdit = null;
          render();
          break;
        case "save-assignees":
          void saveAssignees();
          break;
      }
    },
    { signal },
  );

  detailEl.addEventListener(
    "change",
    (e) => {
      const cb = e.target as HTMLInputElement | null;
      if (!assigneeEdit || cb?.type !== "checkbox") return;
      if (cb.checked) assigneeEdit.checked.add(cb.value);
      else assigneeEdit.checked.delete(cb.value);
      render();
    },
    { signal },
  );

  createForm.root.addEventListener(
    "submit",
    (e) => {
      e.preventDefault();
      void submitCreate();
    },
    { signal },
  );
  createTitle.addEventListener("input", () => render(), { signal });

  // Ctrl / ⌘ + Enter で送る
  const submitOnModEnter = (form: Composer, send: () => void): void => {
    form.textarea.addEventListener(
      "keydown",
      (e: KeyboardEvent) => {
        if (e.key === "Enter" && (e.ctrlKey || e.metaKey) && !e.isComposing) {
          e.preventDefault();
          send();
        }
      },
      { signal },
    );
  };
  submitOnModEnter(commentForm, () => void submitComment());
  submitOnModEnter(createForm, () => void submitCreate());

  repoSelect.addEventListener("change", () => setFilters({ repoId: repoSelect.value || null }), { signal });

  stateSwitch.addEventListener(
    "click",
    (e) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-state]");
      const next = btn?.dataset.state;
      if (next !== "open" && next !== "closed") return;
      // 同じ状態をもう一度押したら、失敗したときだけ読み直す
      if (next === filters.state && !listError) return;
      setFilters({ state: next });
    },
    { signal },
  );

  stateSwitch.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.key !== "ArrowLeft" && e.key !== "ArrowRight") return;
      e.preventDefault();
      const target = e.key === "ArrowLeft" ? stateOpenBtn : stateClosedBtn;
      target.focus();
      target.click();
    },
    { signal },
  );

  mineBtn.addEventListener("click", () => setFilters({ mine: !filters.mine }), { signal });
  refreshBtn.addEventListener(
    "click",
    () => {
      reload();
      if (selected) void loadDetail();
    },
    { signal },
  );

  listEl.addEventListener(
    "click",
    (e) => {
      const row = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>(".issue-row");
      const n = Number(row?.dataset.number);
      if (row?.dataset.repo && Number.isInteger(n) && n > 0) select(row.dataset.repo, n);
    },
    { signal },
  );

  moreBtn.addEventListener("click", () => void loadPage(), { signal });
  backBtn.addEventListener("click", () => closeDetail(), { signal });

  return {
    open(repoId) {
      if (repoId !== undefined && repoId !== filters.repoId) {
        filters.repoId = repoId;
        saveIssueFilters(filters);
        clearDetail();
      }
      connected = options.isConnected();
      const wasOpen = open;
      open = true;
      pageEl.hidden = false;
      document.body.classList.add("issues-open");
      if (!wasOpen) options.onToggle?.(true);
      reload();
      if (selected && !detail) void loadDetail();
    },
    close() {
      if (!open) return;
      open = false;
      listGen++;
      detailGen++;
      listLoading = false;
      detailLoading = false;
      pageEl.hidden = true;
      document.body.classList.remove("issues-open");
      options.onToggle?.(false);
    },
    isOpen: () => open,
    hasDetail: () => selected !== null || creating,
    closeDetail,
    setConnected(next) {
      const was = connected;
      connected = next;
      if (!open) return;
      if (!was && next) {
        // つながったら読めていないものを読み直す
        if (page === 0 || listError) reload();
        if (selected && (!detail || detailError)) void loadDetail();
      }
      render();
    },
    setRepos(next) {
      repos = next.slice();
      render();
    },
    applyI18n() {
      headingEl.textContent = msg("issue.pageTitle");
      repoSelect.setAttribute("aria-label", msg("issue.repoFilter"));
      stateSwitch.setAttribute("aria-label", msg("issue.state"));
      stateOpenBtn.textContent = msg("issue.stateOpen");
      stateClosedBtn.textContent = msg("issue.stateClosed");
      mineBtn.textContent = msg("issue.mine");
      refreshBtn.textContent = msg("issue.refresh");
      newBtn.textContent = msg("issue.new");
      kindSwitch.setAttribute("aria-label", msg("issue.kind"));
      kindIssueBtn.textContent = msg("issue.kindIssue");
      kindPullBtn.textContent = msg("issue.kindPull");
      commentForm.textarea.placeholder = msg("issue.commentPlaceholder");
      commentForm.textarea.setAttribute("aria-label", msg("issue.commentPlaceholder"));
      createHeading.textContent = msg("issue.newTitle");
      createRepoLabel.textContent = msg("issue.repoFilter");
      createTitleLabel.textContent = msg("issue.titleLabel");
      createBodyLabel.textContent = msg("issue.bodyLabel");
      createCancel.textContent = msg("issue.cancel");
      moreBtn.textContent = msg("issue.more");
      backLabelEl.textContent = msg("issue.backToList");
      linkEl.textContent = msg("issue.openOnGitHub");
      render();
    },
  };
}
