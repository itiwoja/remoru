import {
  extractErrorBody,
  formatTemplate,
  iconComment,
  iconIssue,
  type Key,
  type Lang,
  setErrorText,
} from "../core";
import { createMarkdown } from "../markdown";
import type {
  IssueGetResponse,
  IssueLabel,
  IssueState,
  IssueSummary,
  RepoInfo,
} from "../protocol.gen";
import { getEl } from "./dom";
import type { ModalHost } from "./modal";
import type { UiClient } from "./types";

/**
 * SCR-018 Issue：リポジトリの GitHub の Issue を読む（一覧 → 詳細を同じモーダルの中で切り替える）。
 * 本文とコメントは AI の本文と同じ部品（`createMarkdown`）で描き、HTML としては扱わない。
 * 閉じたあと・切り替えたあとに届いた古い応答は世代番号で捨てる。
 */

export interface IssueModal {
  readonly overlay: HTMLElement;
  readonly closeBtn: HTMLElement;
  open(repoId: string, opener?: HTMLElement | null): void;
  /** 閉じた・置き換わったとき。応答待ちの結果を捨てる */
  invalidate(): void;
  setConnected(connected: boolean): void;
  applyI18n(): void;
}

export interface IssueModalOptions {
  signal: AbortSignal;
  client: UiClient;
  modals: ModalHost;
  msg: (key: Key) => string;
  getLang: () => Lang;
  isConnected: () => boolean;
  getRepos: () => ReadonlyArray<RepoInfo>;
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

export function mountIssueModal(options: IssueModalOptions): IssueModal {
  const { signal, client, modals, msg } = options;

  const overlay = getEl<HTMLElement>("issueModal");
  const closeBtn = getEl<HTMLButtonElement>("closeIssue");
  const titleEl = getEl<HTMLElement>("issueTitle");
  const listView = getEl<HTMLElement>("issueListView");
  const stateSwitch = getEl<HTMLElement>("issueStateSwitch");
  const stateOpenBtn = getEl<HTMLButtonElement>("issueStateOpen");
  const stateClosedBtn = getEl<HTMLButtonElement>("issueStateClosed");
  const listEl = getEl<HTMLElement>("issueList");
  const listStatusEl = getEl<HTMLElement>("issueListStatus");
  const moreBtn = getEl<HTMLButtonElement>("issueMoreBtn");
  const detailView = getEl<HTMLElement>("issueDetailView");
  const backBtn = getEl<HTMLButtonElement>("issueBackBtn");
  const linkEl = getEl<HTMLAnchorElement>("issueLink");
  const detailEl = getEl<HTMLElement>("issueDetail");
  const detailStatusEl = getEl<HTMLElement>("issueDetailStatus");

  let repoId: string | null = null;
  let connected = options.isConnected();
  // 一覧
  let state: IssueState = "open";
  let issues: IssueSummary[] = [];
  let page = 0;
  let hasMore = false;
  let listLoading = false;
  let listError: LoadError | null = null;
  let listGen = 0;
  // 詳細（null なら一覧を出す）
  let detailNumber: number | null = null;
  let detail: IssueGetResponse | null = null;
  let detailLoading = false;
  let detailError: LoadError | null = null;
  let detailGen = 0;

  const isOpen = (): boolean => modals.active === overlay;

  function toError(err: unknown): LoadError {
    if (!options.isConnected()) return { text: msg("issue.offline"), raw: null };
    const body = extractErrorBody(err);
    const key: Key =
      body?.code === "INVALID_PARAM"
        ? "issue.notGitHub"
        : body?.code === "NOT_FOUND"
          ? "issue.notFound"
          : "issue.loadFailed";
    return { text: msg(key), raw: body?.message ?? null };
  }

  async function loadPage(): Promise<void> {
    if (!repoId || !client.listIssues) return;
    if (!connected) {
      render();
      return;
    }
    const gen = ++listGen;
    const reqRepoId = repoId;
    const reqPage = page + 1;
    listLoading = true;
    listError = null;
    render();
    try {
      const res = await client.listIssues({ repoId: reqRepoId, state, page: reqPage });
      if (signal.aborted || gen !== listGen) return;
      // 2 ページ目以降は、更新でずれて前のページと重なった分を落とす
      const seen = new Set(issues.map((i) => i.number));
      issues = issues.concat(res.issues.filter((i) => !seen.has(i.number)));
      page = reqPage;
      hasMore = res.hasMore;
    } catch (err) {
      if (signal.aborted || gen !== listGen) return;
      listError = toError(err);
    } finally {
      if (gen === listGen) {
        listLoading = false;
        render();
      }
    }
  }

  async function loadDetail(number: number): Promise<void> {
    if (!repoId || !client.getIssue) return;
    if (!connected) {
      render();
      return;
    }
    const gen = ++detailGen;
    detailLoading = true;
    detailError = null;
    render();
    try {
      const res = await client.getIssue({ repoId, number });
      if (signal.aborted || gen !== detailGen) return;
      detail = res;
    } catch (err) {
      if (signal.aborted || gen !== detailGen) return;
      detailError = toError(err);
    } finally {
      if (gen === detailGen) {
        detailLoading = false;
        render();
      }
    }
  }

  function resetList(nextState: IssueState): void {
    listGen++;
    state = nextState;
    issues = [];
    page = 0;
    hasMore = false;
    listLoading = false;
    listError = null;
  }

  function resetDetail(): void {
    detailGen++;
    detailNumber = null;
    detail = null;
    detailLoading = false;
    detailError = null;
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

  function stateText(s: IssueState): string {
    return msg(s === "closed" ? "issue.stateClosed" : "issue.stateOpen");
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

  function renderList(): void {
    stateOpenBtn.setAttribute("aria-pressed", String(state === "open"));
    stateClosedBtn.setAttribute("aria-pressed", String(state === "closed"));
    const rows = issues.map((issue) => {
      const item = el("div", "issue-item");
      item.setAttribute("role", "listitem");
      const row = el("button", "issue-row");
      row.type = "button";
      row.dataset.number = String(issue.number);
      row.dataset.state = issue.state;
      row.append(iconIssue());

      const main = el("span", "issue-row-main");
      const title = el("span", "issue-row-title");
      title.append(el("span", "issue-num", `#${issue.number}`), document.createTextNode(issue.title));
      main.append(title);
      const labels = labelsEl(issue.labels);
      if (labels) main.append(labels);
      main.append(
        el(
          "span",
          "issue-row-meta",
          formatTemplate(msg("issue.updated"), { author: issue.author, time: formatDate(issue.updatedAt, false) }),
        ),
      );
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
    const res = detail;
    if (!res) {
      detailEl.replaceChildren();
      linkEl.hidden = true;
    } else {
      const { issue } = res;
      const title = el("h3", "issue-detail-title");
      title.append(el("span", "issue-num", `#${issue.number}`), document.createTextNode(issue.title));

      const meta = el("div", "issue-detail-meta");
      const badge = el("span", "issue-badge", stateText(issue.state));
      badge.dataset.state = issue.state;
      meta.append(
        badge,
        el(
          "span",
          "",
          formatTemplate(msg("issue.opened"), { author: issue.author, time: formatDate(issue.createdAt, false) }),
        ),
      );
      const labels = labelsEl(issue.labels);
      if (labels) meta.append(labels);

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

    if (!connected && !res) {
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
    const repo = options.getRepos().find((r) => r.repoId === repoId);
    titleEl.textContent = formatTemplate(msg("issue.title"), { name: repo?.name ?? "" });
    const inDetail = detailNumber !== null;
    listView.hidden = inDetail;
    detailView.hidden = !inDetail;
    if (inDetail) renderDetail();
    else renderList();
  }

  function showDetail(number: number): void {
    resetDetail();
    detailNumber = number;
    render();
    backBtn.focus();
    void loadDetail(number);
  }

  function backToList(): void {
    const from = detailNumber;
    resetDetail();
    render();
    const row = listEl.querySelector<HTMLElement>(`.issue-row[data-number="${from}"]`);
    (row ?? stateSwitch.querySelector<HTMLElement>('[aria-pressed="true"]'))?.focus();
  }

  // ---------- イベント ----------

  stateSwitch.addEventListener(
    "click",
    (e) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button[data-state]");
      const next = btn?.dataset.state;
      if (next !== "open" && next !== "closed") return;
      // 同じ状態をもう一度押したら、失敗したときだけ読み直す
      if (next === state && !listError && (page > 0 || listLoading)) return;
      resetList(next);
      void loadPage();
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

  listEl.addEventListener(
    "click",
    (e) => {
      const row = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>(".issue-row");
      const n = Number(row?.dataset.number);
      if (Number.isInteger(n) && n > 0) showDetail(n);
    },
    { signal },
  );

  moreBtn.addEventListener("click", () => void loadPage(), { signal });
  backBtn.addEventListener("click", () => backToList(), { signal });

  // 詳細を開いている間の Alt+← は一覧へ戻る（ほかのキーはモーダルに任せる）
  detailView.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.altKey && e.key === "ArrowLeft") {
        e.preventDefault();
        backToList();
      }
    },
    { signal },
  );

  return {
    overlay,
    closeBtn,
    open(nextRepoId, opener) {
      repoId = nextRepoId;
      connected = options.isConnected();
      resetDetail();
      resetList("open");
      render();
      modals.open(overlay, opener);
      void loadPage();
    },
    invalidate() {
      resetDetail();
      resetList("open");
      repoId = null;
    },
    setConnected(next) {
      const was = connected;
      connected = next;
      if (!isOpen() || !repoId) return;
      if (!was && next) {
        // つながったら読めていないものを読み直す
        if (detailNumber !== null && !detail) void loadDetail(detailNumber);
        else if (detailNumber === null && (page === 0 || listError)) void loadPage();
        else render();
        return;
      }
      render();
    },
    applyI18n() {
      closeBtn.setAttribute("aria-label", msg("common.close"));
      stateSwitch.setAttribute("aria-label", msg("issue.state"));
      stateOpenBtn.textContent = msg("issue.stateOpen");
      stateClosedBtn.textContent = msg("issue.stateClosed");
      moreBtn.textContent = msg("issue.more");
      backBtn.textContent = `← ${msg("issue.back")}`;
      linkEl.textContent = msg("issue.openOnGitHub");
      render();
    },
  };
}
