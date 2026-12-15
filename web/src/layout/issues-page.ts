import {
  extractErrorBody,
  formatTemplate,
  iconComment,
  iconIssue,
  ISSUES_STORAGE_KEY,
  type Key,
  type Lang,
  setErrorText,
} from "../core";
import { createMarkdown } from "../markdown";
import type { IssueGetResponse, IssueLabel, IssueState, IssueSummary, RepoInfo } from "../protocol.gen";
import { getEl } from "./dom";
import type { UiClient } from "./types";

/**
 * SCR-018 Issue のページ：チャットの場所に出し、登録したリポジトリの GitHub の Issue を
 * リポジトリ・状態・自分のアサインで絞って読む（左に一覧、右に詳細）。
 * 本文とコメントは AI の本文と同じ部品（`createMarkdown`）で描き、HTML としては扱わない。
 * 絞り込みを変えた・閉じたあとに届いた古い応答は世代番号で捨てる。
 */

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
  /** null ならすべてのリポジトリ */
  repoId: string | null;
  state: IssueState;
  mine: boolean;
}

interface LoadError {
  text: string;
  raw: string | null;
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
  const def: IssueFilters = { repoId: null, state: "open", mine: false };
  try {
    const raw = localStorage.getItem(ISSUES_STORAGE_KEY);
    if (!raw) return def;
    const p = JSON.parse(raw) as Partial<IssueFilters>;
    return {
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
        state: filters.state,
        assignedToMe: filters.mine,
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
    stateOpenBtn.setAttribute("aria-pressed", String(filters.state === "open"));
    stateClosedBtn.setAttribute("aria-pressed", String(filters.state === "closed"));
    mineBtn.setAttribute("aria-pressed", String(filters.mine));
    countEl.textContent =
      totalCount !== null && !listError ? formatTemplate(msg("issue.count"), { count: String(totalCount) }) : "";
    refreshBtn.disabled = !connected || listLoading;
  }

  function renderList(): void {
    const rows = issues.map((issue) => {
      const item = el("div", "issue-item");
      item.setAttribute("role", "listitem");
      const row = el("button", "issue-row");
      row.type = "button";
      row.dataset.repo = issue.repoId;
      row.dataset.number = String(issue.number);
      row.dataset.state = issue.state;
      const isSel = selected?.repoId === issue.repoId && selected.number === issue.number;
      if (isSel) row.setAttribute("aria-current", "true");
      row.append(iconIssue());

      const main = el("span", "issue-row-main");
      const title = el("span", "issue-row-title");
      title.append(el("span", "issue-num", `#${issue.number}`), document.createTextNode(issue.title));
      main.append(title);
      const labels = labelsEl(issue.labels);
      if (labels) main.append(labels);
      const meta = el(
        "span",
        "issue-row-meta",
        formatTemplate(msg("issue.updated"), {
          repo: repoName(issue.repoId),
          author: issue.author,
          time: formatDate(issue.updatedAt, false),
        }),
      );
      main.append(meta);
      const assignees = assigneesEl(issue.assignees);
      if (assignees) main.append(assignees);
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

  function renderDetail(): void {
    pageEl.dataset.view = selected ? "detail" : "list";
    const res = detail;
    if (!res) {
      detailEl.replaceChildren();
      linkEl.hidden = true;
    } else {
      const { issue } = res;
      const title = el("h2", "issue-detail-title");
      title.append(el("span", "issue-num", `#${issue.number}`), document.createTextNode(issue.title));

      const meta = el("div", "issue-detail-meta");
      const badge = el("span", "issue-badge", msg(issue.state === "closed" ? "issue.stateClosed" : "issue.stateOpen"));
      badge.dataset.state = issue.state;
      meta.append(
        badge,
        el("span", "issue-detail-repo", repoName(issue.repoId)),
        el(
          "span",
          "",
          formatTemplate(msg("issue.opened"), { author: issue.author, time: formatDate(issue.createdAt, false) }),
        ),
      );
      const labels = labelsEl(issue.labels);
      if (labels) meta.append(labels);
      const assignees = assigneesEl(issue.assignees);
      if (assignees) meta.append(assignees);

      const parts: HTMLElement[] = [title, meta, post(issue.author, issue.createdAt, issue.body)];
      for (const c of res.comments) parts.push(post(c.author, c.createdAt, c.body));
      if (res.commentsTruncated) parts.push(el("div", "issue-note", msg("issue.commentsTruncated")));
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
    if (!selected) return;
    clearDetail();
    render();
  }

  // ---------- イベント ----------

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
    hasDetail: () => selected !== null,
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
      moreBtn.textContent = msg("issue.more");
      backLabelEl.textContent = msg("issue.backToList");
      linkEl.textContent = msg("issue.openOnGitHub");
      render();
    },
  };
}
