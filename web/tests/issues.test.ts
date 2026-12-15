import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import indexHtml from "../index.html?raw";
import type { IssueGetResponse, IssueListResponse, IssueSummary, RepoInfo } from "../src/protocol.gen";
import { ISSUES_STORAGE_KEY, t } from "../src/core";
import { initUi, type UiClient, type UiController } from "../src/layout";
import { isSafeIssueUrl, loadIssueFilters } from "../src/layout/issues-page";

function loadBody(): void {
  const match = indexHtml.match(/<body[^>]*>([\s\S]*?)<\/body>/i);
  document.body.innerHTML = (match ? match[1] : indexHtml).replace(/<script\b[^>]*>[\s\S]*?<\/script>/gi, "");
  document.body.className = "";
  document.documentElement.lang = "ja";
}

async function flush(): Promise<void> {
  for (let i = 0; i < 5; i++) await Promise.resolve();
}

const r1: RepoInfo = { repoId: "r1", name: "remoru", defaultBranch: "main", harness: "pi", status: "ready" };
const r2: RepoInfo = { repoId: "r2", name: "web", defaultBranch: "main", harness: "pi", status: "ready" };
const wip: RepoInfo = { repoId: "r3", name: "wip", defaultBranch: "", harness: "pi", status: "cloning" };

function issue(number: number, extra: Partial<IssueSummary> = {}): IssueSummary {
  return {
    repoId: "r1",
    kind: "issue",
    number,
    title: `Issue ${number}`,
    state: "open",
    author: "octo",
    assignees: [],
    labels: [],
    comments: 0,
    createdAt: "2026-12-01T00:00:00Z",
    updatedAt: "2026-12-02T00:00:00Z",
    url: `https://github.com/o/r/issues/${number}`,
    ...extra,
  };
}

const list = (issues: IssueSummary[], hasMore = false): IssueListResponse => ({
  issues,
  totalCount: issues.length,
  hasMore,
});

const $ = <T extends HTMLElement = HTMLElement>(id: string): T => document.getElementById(id) as T;
const rows = (): HTMLElement[] => [...document.querySelectorAll<HTMLElement>(".issue-row")];

describe("SCR-018 Issue のページ", () => {
  let ui: UiController | null = null;

  beforeEach(() => {
    localStorage.clear();
    loadBody();
  });

  afterEach(() => {
    ui?.destroy();
    ui = null;
    document.body.innerHTML = "";
  });

  function mount(client: UiClient, repos: RepoInfo[] = [r1, r2]): void {
    ui = initUi({ client });
    ui.setConnected(true);
    ui.setRepos(repos);
  }

  it("レールのアイコンで開閉し、開くとチャットの代わりに出してすべてのリポジトリの Open を読む", async () => {
    const listIssues = vi.fn().mockResolvedValue({
      issues: [
        issue(3, {
          comments: 2,
          assignees: ["octo", "hubot"],
          labels: [
            { name: "bug", color: "d73a4a" },
            { name: "x", color: "red;" },
          ],
        }),
        issue(8, { repoId: "r2" }),
      ],
      totalCount: 41,
      hasMore: true,
    } satisfies IssueListResponse);
    mount({ listIssues }, [r1, r2, wip]);

    const rail = $<HTMLButtonElement>("railIssues");
    expect(rail.hidden).toBe(false);
    expect(rail.getAttribute("aria-pressed")).toBe("false");
    rail.click();
    expect(rail.getAttribute("aria-pressed")).toBe("true");
    expect($("issuesPage").hidden).toBe(false);
    expect(document.body.classList.contains("issues-open")).toBe(true);
    expect($("issueListStatus").textContent).toBe(t("ja", "issue.loading"));
    await flush();

    expect(listIssues).toHaveBeenCalledWith({ repoIds: [], kind: "issue", state: "open", assignedToMe: false, page: 1 });
    // clone 中のリポジトリは選択肢に出さない
    const opts = [...$<HTMLSelectElement>("issuesRepoSelect").options].map((o) => o.textContent);
    expect(opts).toEqual([t("ja", "issue.allRepos"), "remoru", "web"]);
    expect($("issuesCount").textContent).toBe("41 件");
    const [a, b] = rows();
    expect(a.querySelector(".issue-row-title")!.textContent).toBe("#3Issue 3");
    expect(a.querySelector(".issue-row-meta")!.textContent).toContain("remoru · octo ·");
    expect(b.querySelector(".issue-row-meta")!.textContent).toContain("web · octo ·");
    expect(a.querySelector(".issue-assignees")!.textContent).toBe("担当 octo, hubot");
    expect(a.querySelector(".issue-comments")!.textContent).toBe("2");
    const dots = [...a.querySelectorAll<HTMLElement>(".issue-label-dot")];
    expect(dots[0].style.background).not.toBe("");
    expect(dots[1].style.background).toBe("");
    expect($("issueDetailStatus").textContent).toBe(t("ja", "issue.selectHint"));

    // 続きのページは重なった分を落として足す
    listIssues.mockResolvedValueOnce(list([issue(8, { repoId: "r2" }), issue(2)]));
    $("issueMoreBtn").click();
    await flush();
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: [], kind: "issue", state: "open", assignedToMe: false, page: 2 });
    expect(rows().map((r) => `${r.dataset.repo}#${r.dataset.number}`)).toEqual(["r1#3", "r2#8", "r1#2"]);
    expect($("issueMoreBtn").hidden).toBe(true);

    rail.click();
    expect($("issuesPage").hidden).toBe(true);
    expect(document.body.classList.contains("issues-open")).toBe(false);
    expect(rail.getAttribute("aria-pressed")).toBe("false");
  });

  it("リポジトリ・状態・自分にアサインで絞り込み、ブラウザに覚える。古い応答は捨てる", async () => {
    let resolveFirst!: (v: IssueListResponse) => void;
    const listIssues = vi
      .fn()
      .mockReturnValueOnce(new Promise<IssueListResponse>((r) => (resolveFirst = r)))
      .mockResolvedValue(list([]));
    mount({ listIssues });
    ui!.openIssuesPage();

    const select = $<HTMLSelectElement>("issuesRepoSelect");
    select.value = "r2";
    select.dispatchEvent(new Event("change"));
    await flush();
    resolveFirst(list([issue(1)]));
    await flush();
    expect(rows()).toHaveLength(0);
    expect($("issueListStatus").textContent).toBe(t("ja", "issue.empty"));
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: ["r2"], kind: "issue", state: "open", assignedToMe: false, page: 1 });

    $("issuesStateClosed").click();
    await flush();
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: ["r2"], kind: "issue", state: "closed", assignedToMe: false, page: 1 });

    const mine = $<HTMLButtonElement>("issuesMineBtn");
    mine.click();
    await flush();
    expect(mine.getAttribute("aria-pressed")).toBe("true");
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: ["r2"], kind: "issue", state: "closed", assignedToMe: true, page: 1 });

    expect(JSON.parse(localStorage.getItem(ISSUES_STORAGE_KEY)!)).toEqual({ kind: "issue", repoId: "r2", state: "closed", mine: true });
    expect(loadIssueFilters()).toEqual({ kind: "issue", repoId: "r2", state: "closed", mine: true });
  });

  it("一覧の行は、リポジトリで絞っているとリポジトリ名を省き、今年の日付は年を省く", async () => {
    const year = new Date().getFullYear();
    const listIssues = vi.fn().mockResolvedValue(
      list([
        issue(1, { repoId: "r2", updatedAt: `${year}-03-04T12:00:00Z` }),
        issue(2, { repoId: "r2", updatedAt: "2001-03-04T12:00:00Z" }),
      ]),
    );
    mount({ listIssues });
    document.querySelector<HTMLButtonElement>('[data-issues="r2"]')!.click();
    await flush();
    const [a, b] = rows().map((r) => r.querySelector(".issue-row-meta")!.textContent!);
    expect(a.startsWith("octo · ")).toBe(true);
    expect(a).not.toContain(String(year));
    expect(b).toContain("2001");
  });

  it("サイドバーの行のボタンはそのリポジトリに絞って開く。ワークツリーを選ぶとチャットに戻る", async () => {
    const listIssues = vi.fn().mockResolvedValue(list([]));
    mount({ listIssues, listWorktrees: vi.fn().mockResolvedValue([]) });
    const btn = document.querySelector<HTMLButtonElement>('[data-issues="r2"]')!;
    btn.click();
    await flush();
    expect($("issuesPage").hidden).toBe(false);
    expect($<HTMLSelectElement>("issuesRepoSelect").value).toBe("r2");
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: ["r2"], kind: "issue", state: "open", assignedToMe: false, page: 1 });

    await ui!.selectWorktree("r1", "main", null);
    expect($("issuesPage").hidden).toBe(true);
    expect($("railIssues").getAttribute("aria-pressed")).toBe("false");
  });

  it("覚えていたリポジトリが消えていたら、すべてのリポジトリで読む", async () => {
    localStorage.setItem(ISSUES_STORAGE_KEY, JSON.stringify({ repoId: "gone", state: "open", mine: false }));
    const listIssues = vi.fn().mockResolvedValue(list([]));
    mount({ listIssues });
    ui!.openIssuesPage();
    await flush();
    expect(listIssues).toHaveBeenCalledWith({ repoIds: [], kind: "issue", state: "open", assignedToMe: false, page: 1 });
    expect($<HTMLSelectElement>("issuesRepoSelect").value).toBe("");
  });

  it("行を押すと右に本文とコメントを Markdown として描き、HTML は解釈しない", async () => {
    const listIssues = vi.fn().mockResolvedValue(list([issue(5, { repoId: "r2" }), issue(6)]));
    const res: IssueGetResponse = {
      issue: {
        ...issue(5, { repoId: "r2", state: "closed", title: "<b>bold</b>", assignees: ["octo"] }),
        body: "# 手順\n\n<img src=x onerror=alert(1)>",
      },
      comments: [{ author: "hubot", body: "**直しました**", createdAt: "2026-12-03T00:00:00Z" }],
      commentsTruncated: true,
      pull: null,
    };
    const getIssue = vi.fn().mockResolvedValue(res);
    mount({ listIssues, getIssue });
    ui!.openIssuesPage();
    await flush();
    rows()[0].click();
    expect(rows()[0].getAttribute("aria-current")).toBe("true");
    expect(rows()[1].hasAttribute("aria-current")).toBe(false);
    expect($("issueDetailStatus").textContent).toBe(t("ja", "issue.loading"));
    await flush();

    expect(getIssue).toHaveBeenCalledWith({ repoId: "r2", number: 5 });
    const detail = $("issueDetail");
    expect(detail.querySelector(".issue-detail-title")!.textContent).toBe("#5<b>bold</b>");
    expect(detail.querySelector("b")).toBeNull();
    expect(detail.querySelector("img")).toBeNull();
    expect(detail.querySelector(".issue-badge")!.textContent).toBe(t("ja", "issue.stateClosed"));
    expect(detail.querySelector(".issue-detail-repo")!.textContent).toBe("web");
    const posts = detail.querySelectorAll(".issue-post");
    expect(posts).toHaveLength(2);
    expect(posts[0].querySelector(".md h1")!.textContent).toBe("手順");
    expect(posts[1].querySelector(".md strong")!.textContent).toBe("直しました");
    expect(detail.querySelector(".issue-note")!.textContent).toBe(t("ja", "issue.commentsTruncated"));
    expect($<HTMLAnchorElement>("issueLink").hidden).toBe(false);
    expect($<HTMLAnchorElement>("issueLink").href).toBe("https://github.com/o/r/issues/5");
    expect($("issueDetailStatus").hidden).toBe(true);
  });

  it("ホストのエラーを絞り込みから決めた文言にし、ホストの文言は title にだけ出す", async () => {
    const invalid = { code: "INVALID_PARAM", message: "ホストの文言", details: null };
    const listIssues = vi.fn().mockRejectedValue(invalid);
    mount({ listIssues });
    ui!.openIssuesPage();
    await flush();
    const status = $("issueListStatus");
    expect(status.textContent).toBe(t("ja", "issue.noGitHubRepos"));
    expect(status.title).toBe("ホストの文言");
    expect(status.dataset.error).toBe("true");

    $("issuesMineBtn").click();
    await flush();
    expect(status.textContent).toBe(t("ja", "issue.needAuth"));

    $("issuesMineBtn").click();
    const select = $<HTMLSelectElement>("issuesRepoSelect");
    select.value = "r1";
    select.dispatchEvent(new Event("change"));
    await flush();
    expect(status.textContent).toBe(t("ja", "issue.notGitHub"));

    // 同じ状態をもう一度押すと読み直す
    listIssues.mockResolvedValueOnce(list([issue(1)]));
    $("issuesStateOpen").click();
    await flush();
    expect(rows()).toHaveLength(1);
    expect(status.hidden).toBe(true);
  });

  it("切断中は読まずに案内を出し、つながったら読む。「更新」で取り直す", async () => {
    const listIssues = vi.fn().mockResolvedValue(list([issue(1)]));
    mount({ listIssues });
    ui!.setConnected(false);
    ui!.openIssuesPage();
    await flush();
    expect(listIssues).not.toHaveBeenCalled();
    expect($("issueListStatus").textContent).toBe(t("ja", "issue.offline"));
    expect($<HTMLButtonElement>("issuesRefreshBtn").disabled).toBe(true);

    ui!.setConnected(true);
    await flush();
    expect(listIssues).toHaveBeenCalledTimes(1);
    expect(rows()).toHaveLength(1);

    $("issuesRefreshBtn").click();
    await flush();
    expect(listIssues).toHaveBeenCalledTimes(2);
  });

  it("Issue を読めないクライアントではレールのアイコンを出さない", () => {
    mount({});
    expect($("railIssues").hidden).toBe(true);
    expect(document.querySelector("[data-issues]")).toBeNull();
  });

  it("行を選ぶと詳細ビューに切り替わり、戻るボタンで一覧に戻る", async () => {
    const listIssues = vi.fn().mockResolvedValue(list([issue(5)]));
    const getIssue = vi.fn().mockResolvedValue({
      issue: { ...issue(5), body: "hello" },
      comments: [],
      commentsTruncated: false,
      pull: null,
    } satisfies IssueGetResponse);
    mount({ listIssues, getIssue });
    ui!.openIssuesPage();
    await flush();

    expect($("issuesPage").dataset.view).toBe("list");
    expect($("issueBackLabel").textContent).toBe(t("ja", "issue.backToList"));

    rows()[0].click();
    await flush();
    expect($("issuesPage").dataset.view).toBe("detail");
    expect(rows()[0].getAttribute("aria-current")).toBe("true");

    $("issueBackBtn").click();
    expect($("issuesPage").dataset.view).toBe("list");
    expect(rows()[0].hasAttribute("aria-current")).toBe(false);
    expect($("issueDetail").childElementCount).toBe(0);
  });

  it("モバイル画面では戻る操作（popstate）で詳細から一覧へ戻り、次の戻るでページを閉じる", async () => {
    vi.stubGlobal("matchMedia", () => ({
      matches: true,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    }));
    try {
      const listIssues = vi.fn().mockResolvedValue(list([issue(5)]));
      const getIssue = vi.fn().mockResolvedValue({
        issue: { ...issue(5), body: "hello" },
        comments: [],
        commentsTruncated: false,
        pull: null,
      } satisfies IssueGetResponse);
      mount({ listIssues, getIssue });
      ui!.openIssuesPage();
      await flush();

      rows()[0].click();
      await flush();
      expect($("issuesPage").dataset.view).toBe("detail");

      window.dispatchEvent(new Event("popstate"));
      expect($("issuesPage").hidden).toBe(false);
      expect($("issuesPage").dataset.view).toBe("list");

      window.dispatchEvent(new Event("popstate"));
      expect($("issuesPage").hidden).toBe(true);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  const detailOf = (n: number, extra: Partial<IssueGetResponse> = {}): IssueGetResponse => ({
    issue: { ...issue(n), body: "hello" },
    comments: [],
    commentsTruncated: false,
    pull: null,
    ...extra,
  });
  const btn = (action: string): HTMLButtonElement =>
    document.querySelector<HTMLButtonElement>(`#issueDetail button[data-action="${action}"]`)!;

  it("種類を PR にすると is:pull で読み、自分にアサインは隠す。詳細は読むだけで、差分とレビューを文字列で描く", async () => {
    const pr = issue(2, { kind: "pull", title: "直す" });
    const listIssues = vi.fn().mockResolvedValue(list([pr]));
    const getIssue = vi.fn().mockResolvedValue({
      issue: { ...pr, body: "" },
      comments: [],
      commentsTruncated: false,
      pull: {
        base: "main",
        head: "fix",
        draft: true,
        merged: false,
        requestedReviewers: ["me"],
        additions: 2,
        deletions: 1,
        changedFiles: 2,
        files: [
          { path: "a.ts", status: "modified", additions: 2, deletions: 1, patch: "@@ -1 +1 @@\n-<b>old</b>\n+new" },
          { path: "b.png", status: "added", additions: 0, deletions: 0, patch: "" },
        ],
        filesTruncated: false,
        reviews: [{ author: "hubot", state: "changes_requested", body: "直して", submittedAt: "2026-12-03T00:00:00Z" }],
      },
    } satisfies IssueGetResponse);
    mount({ listIssues, getIssue, commentIssue: vi.fn(), setAssignees: vi.fn(), listAssignable: vi.fn() });
    ui!.openIssuesPage();
    await flush();
    $("issuesMineBtn").click();
    await flush();
    $("issuesKindPull").click();
    await flush();
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: [], kind: "pull", state: "open", assignedToMe: false, page: 1 });
    expect($("issuesMineBtn").hidden).toBe(true);
    expect(rows()[0].dataset.kind).toBe("pull");

    rows()[0].click();
    await flush();
    const detail = $("issueDetail");
    expect(detail.querySelector('.issue-badge[data-state="draft"]')).not.toBeNull();
    expect(detail.querySelector(".pull-branches")!.textContent).toBe("fix → main");
    expect(detail.querySelector('.pull-review-state[data-state="changes_requested"]')).not.toBeNull();
    const files = detail.querySelectorAll<HTMLDetailsElement>(".pull-file");
    expect(files).toHaveLength(2);
    // 差分は開いたときに組み立て、HTML として解釈しない
    expect(files[0].querySelector(".pull-patch")).toBeNull();
    files[0].open = true;
    files[0].dispatchEvent(new Event("toggle"));
    const lines = [...files[0].querySelectorAll<HTMLElement>(".pull-line")];
    expect(lines.map((l) => l.dataset.kind)).toEqual(["hunk", "del", "add"]);
    expect(lines[1].textContent).toBe("-<b>old</b>");
    expect(detail.querySelector("b")).toBeNull();
    // 描き直しても開いたまま
    $("issuesMineBtn").focus();
    ui!.setRepos([r1, r2]);
    expect($("issueDetail").querySelector<HTMLDetailsElement>('.pull-file[data-path="a.ts"]')!.open).toBe(true);
    // 書き込みの欄は出さない
    expect($("issueDetail").querySelector(".issue-compose")).toBeNull();
    expect($("issueDetail").querySelector('[data-action="edit-assignees"]')).toBeNull();
  });

  it("コメントを送ると詳細と一覧の件数に足し、失敗したら入力を残してエラーを出す", async () => {
    const listIssues = vi.fn().mockResolvedValue(list([issue(5)]));
    const getIssue = vi.fn().mockResolvedValue(detailOf(5));
    const commentIssue = vi
      .fn()
      .mockRejectedValueOnce({ code: "NOT_FOUND", message: "権限がありません" })
      .mockResolvedValueOnce({ comment: { author: "me", body: "**了解**", createdAt: "2026-12-04T00:00:00Z" } });
    mount({ listIssues, getIssue, commentIssue });
    ui!.openIssuesPage();
    await flush();
    rows()[0].click();
    await flush();

    const ta = $("issueDetail").querySelector<HTMLTextAreaElement>(".issue-compose textarea")!;
    ta.value = "**了解**";
    btn("comment").click();
    await flush();
    expect(ta.value).toBe("**了解**");
    expect($("issueDetail").querySelector(".issue-compose-error")!.textContent).toBe(t("ja", "issue.writeNotFound"));

    // Ctrl+Enter でも送れる
    ta.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", ctrlKey: true, bubbles: true }));
    await flush();
    expect(commentIssue).toHaveBeenLastCalledWith({ repoId: "r1", number: 5, body: "**了解**" });
    expect(ta.value).toBe("");
    const posts = $("issueDetail").querySelectorAll(".issue-post");
    expect(posts[posts.length - 1].querySelector("strong")!.textContent).toBe("me");
    expect(rows()[0].querySelector(".issue-comments")!.textContent).toBe("1");
  });

  it("担当を変更する：候補から選んで保存し、一覧の行にも反映する", async () => {
    const listIssues = vi.fn().mockResolvedValue(list([issue(5, { assignees: ["octo"] })]));
    const getIssue = vi.fn().mockResolvedValue(detailOf(5, { issue: { ...issue(5, { assignees: ["octo"] }), body: "" } }));
    const listAssignable = vi.fn().mockResolvedValue({ logins: ["me", "hubot"] });
    const setAssignees = vi.fn().mockResolvedValue({ assignees: ["me"] });
    mount({ listIssues, getIssue, listAssignable, setAssignees });
    ui!.openIssuesPage();
    await flush();
    rows()[0].click();
    await flush();

    btn("edit-assignees").click();
    await flush();
    expect(listAssignable).toHaveBeenCalledWith({ repoId: "r1" });
    const boxes = () => [...document.querySelectorAll<HTMLInputElement>(".issue-assignee-option input")];
    // 今の担当者（候補に無い octo）も外せるように並べる
    expect(boxes().map((b) => [b.value, b.checked])).toEqual([["me", false], ["hubot", false], ["octo", true]]);
    boxes()[0].click();
    boxes()[2].click();
    btn("save-assignees").click();
    await flush();
    expect(setAssignees).toHaveBeenCalledWith({ repoId: "r1", number: 5, assignees: ["me"] });
    expect(document.querySelector(".issue-assignee-editor")).toBeNull();
    expect(rows()[0].querySelector(".issue-assignees")!.textContent).toContain("me");
  });

  it("起票：PR の一覧から開いても、作ったら Issue の Open にして作った Issue を選ぶ", async () => {
    localStorage.setItem(ISSUES_STORAGE_KEY, JSON.stringify({ kind: "pull", repoId: null, state: "closed", mine: false }));
    const listIssues = vi.fn().mockResolvedValue(list([]));
    const getIssue = vi.fn().mockResolvedValue(detailOf(9, { issue: { ...issue(9, { repoId: "r2" }), body: "b" } }));
    const createIssue = vi.fn().mockResolvedValue({ issue: issue(9, { repoId: "r2" }) });
    mount({ listIssues, getIssue, createIssue });
    ui!.openIssuesPage();
    await flush();

    $("issuesNewBtn").click();
    expect($("issuesPage").dataset.view).toBe("detail");
    const form = $("issueDetail").querySelector<HTMLFormElement>("form.issue-create")!;
    const submit = form.querySelector<HTMLButtonElement>('button[data-action="create"]')!;
    expect(submit.disabled).toBe(true);
    form.querySelector<HTMLSelectElement>("select")!.value = "r2";
    const title = form.querySelector<HTMLInputElement>("input")!;
    title.value = "  落ちる  ";
    title.dispatchEvent(new Event("input"));
    expect(submit.disabled).toBe(false);
    form.querySelector("textarea")!.value = "手順";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(createIssue).toHaveBeenCalledWith({ repoId: "r2", title: "落ちる", body: "手順" });
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: [], kind: "issue", state: "open", assignedToMe: false, page: 1 });
    expect(getIssue).toHaveBeenCalledWith({ repoId: "r2", number: 9 });
    expect($("issueDetail").querySelector("form.issue-create")).toBeNull();
  });

  it("起票のキャンセルで一覧に戻る。書き込みの API が無ければ起票を出さない", async () => {
    const listIssues = vi.fn().mockResolvedValue(list([]));
    mount({ listIssues, createIssue: vi.fn() });
    ui!.openIssuesPage();
    await flush();
    $("issuesNewBtn").click();
    btn("cancel-create").click();
    expect($("issuesPage").dataset.view).toBe("list");
    ui!.destroy();
    loadBody();
    mount({ listIssues });
    ui!.openIssuesPage();
    await flush();
    expect($("issuesNewBtn").hidden).toBe(true);
  });

  it("GitHub で開くのは https だけ", () => {
    expect(isSafeIssueUrl("https://github.com/o/r/issues/1")).toBe(true);
    expect(isSafeIssueUrl("javascript:alert(1)")).toBe(false);
    expect(isSafeIssueUrl("http://github.com/o/r/issues/1")).toBe(false);
    expect(isSafeIssueUrl("not a url")).toBe(false);
  });
});
