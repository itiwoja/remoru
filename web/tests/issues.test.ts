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

    expect(listIssues).toHaveBeenCalledWith({ repoIds: [], state: "open", assignedToMe: false, page: 1 });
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
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: [], state: "open", assignedToMe: false, page: 2 });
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
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: ["r2"], state: "open", assignedToMe: false, page: 1 });

    $("issuesStateClosed").click();
    await flush();
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: ["r2"], state: "closed", assignedToMe: false, page: 1 });

    const mine = $<HTMLButtonElement>("issuesMineBtn");
    mine.click();
    await flush();
    expect(mine.getAttribute("aria-pressed")).toBe("true");
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: ["r2"], state: "closed", assignedToMe: true, page: 1 });

    expect(JSON.parse(localStorage.getItem(ISSUES_STORAGE_KEY)!)).toEqual({ repoId: "r2", state: "closed", mine: true });
    expect(loadIssueFilters()).toEqual({ repoId: "r2", state: "closed", mine: true });
  });

  it("サイドバーの行のボタンはそのリポジトリに絞って開く。ワークツリーを選ぶとチャットに戻る", async () => {
    const listIssues = vi.fn().mockResolvedValue(list([]));
    mount({ listIssues, listWorktrees: vi.fn().mockResolvedValue([]) });
    const btn = document.querySelector<HTMLButtonElement>('[data-issues="r2"]')!;
    btn.click();
    await flush();
    expect($("issuesPage").hidden).toBe(false);
    expect($<HTMLSelectElement>("issuesRepoSelect").value).toBe("r2");
    expect(listIssues).toHaveBeenLastCalledWith({ repoIds: ["r2"], state: "open", assignedToMe: false, page: 1 });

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
    expect(listIssues).toHaveBeenCalledWith({ repoIds: [], state: "open", assignedToMe: false, page: 1 });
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

  it("GitHub で開くのは https だけ", () => {
    expect(isSafeIssueUrl("https://github.com/o/r/issues/1")).toBe(true);
    expect(isSafeIssueUrl("javascript:alert(1)")).toBe(false);
    expect(isSafeIssueUrl("http://github.com/o/r/issues/1")).toBe(false);
    expect(isSafeIssueUrl("not a url")).toBe(false);
  });
});
