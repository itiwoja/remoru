import type { ChatUiController, HistoryViewController } from "../chat";
import type { FilesUiController } from "../files";
import { clearSavedToken, type HistoryReloadReason, type StorageLike } from "../conn";
import {
  type ConnStore,
  defaultScheduler,
  mergeOlderMessages,
  type Scheduler,
  sortAscendingUnique,
} from "../core";
import type {
  AiLoginAnswer,
  AiLoginStart,
  AiLoginStartResponse,
  AiLoginStepEvent,
  AiProviderDelete,
  AiProviderSave,
  AiProvidersResponse,
  AiUsage,
  AiUsageResponse,
  Envelope,
  ErrorBody,
  ErrorCode,
  ErrorDetails,
  HarnessKind,
  HistLoad,
  HistLoadResponse,
  IssueAssignable,
  IssueAssignableResponse,
  IssueCommentCreate,
  IssueCommentResponse,
  IssueCreate,
  IssueCreateResponse,
  IssueGet,
  IssueGetResponse,
  IssueList,
  IssueListResponse,
  IssueSetAssignees,
  IssueSetAssigneesResponse,
  IssueSummary,
  PullDetail,
  HistMessage,
  RepoAdd,
  RepoAddResponse,
  RepoChanged,
  RepoCloneProgress,
  RepoDelete,
  RepoInfo,
  RepoListResponse,
  TreeCreate,
  TreeDelete,
  TreeList,
  TreeListResponse,
  WorktreeInfo,
} from "../protocol.gen";
import type { ShellUiController, TrackedShellRun } from "../shell";
import type { UiClient, UiController } from "../layout";

export const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;

export interface BridgeTransport {
  send(type: string, data: unknown): string | null;
  onMessage(listener: (env: Envelope) => void): () => void;
  setActiveSession(sessionId: string | null): void;
  disconnect(): void;
  forgetToken?: () => void;
  onHistoryReload?: (
    listener: (
      sessionId: string | null,
      reason: HistoryReloadReason,
      requestId: string | null,
    ) => void,
  ) => () => void;
}

export class BridgeError extends Error {
  readonly code: ErrorCode;
  readonly details: ErrorDetails | null;
  readonly error: ErrorBody;

  constructor(body: ErrorBody) {
    super(body.message);
    this.name = "BridgeError";
    this.code = body.code;
    this.details = body.details;
    this.error = body;
  }
}

export interface CreateUiClientOptions {
  timeoutMs?: number;
  scheduler?: Scheduler;
}

export interface RequestOptions {
  timeoutMs?: number;
}

export interface BridgeUiClient extends UiClient {
  request<T = unknown>(type: string, data: unknown, options?: RequestOptions): Promise<T>;
  getPendingCount(): number;
  consumeTrackedHistLoadRef(ref: string): boolean;
  dispose(): void;
}

export interface BindUiBridgeOptions {
  client: BridgeTransport;
  ui: UiController;
  uiClient?: BridgeUiClient;
  store?: ConnStore;
  historyView?: HistoryViewController | null;
  shellUi?: ShellUiController | null;
  chatUi?: ChatUiController | null;
  filesUi?: FilesUiController | null;
  threadEl?: HTMLElement | null;
  manageThread?: boolean;
  hostLabel?: string;
  localStorage?: StorageLike;
  sessionStorage?: StorageLike;
  fetchReposOnWelcome?: boolean;
}

export interface UiBridgeController {
  handleSelectSession(sessionId: string | null, repoId: string, branch: string): void;
  handleForgetToken(): void;
  setShellUi(shellUi: ShellUiController | null): void;
  setChatUi(chatUi: ChatUiController | null): void;
  setFilesUi(filesUi: FilesUiController | null): void;
  setHistoryView(historyView: HistoryViewController | null): void;
  dispose(): void;
}

interface PendingEntry {
  resolve: (value: unknown) => void;
  reject: (reason?: unknown) => void;
  timer: unknown;
}

function isHistLoadResponse(data: unknown): data is HistLoadResponse {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return Array.isArray(rec.messages);
}

function isRepoChanged(data: unknown): data is RepoChanged {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return Array.isArray(rec.repos);
}

function isRepoCloneProgress(data: unknown): data is RepoCloneProgress {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return typeof rec.repoId === "string" && typeof rec.phase === "string";
}

interface CardReconcileMeta {
  baselineMaxSeq: number;
  matchedSeq: number | null;
}

interface LiveShellCardInfo {
  cardEl: HTMLElement;
  sessionId: string | null;
  runId: string | null;
  explicitSeq: number | null;
  state: string | null;
  exitCode: number | null;
  command: string;
}

export interface ShellHistoryReconcilerOptions {
  threadEl: HTMLElement | null;
  getShellUi?: () => ShellUiController | null;
}

export interface ShellHistoryReconciler {
  reconcileForRender(
    messages: ReadonlyArray<HistMessage>,
    sessionId?: string | null,
  ): HistMessage[];
  noteSessionLoaded(sessionId: string | null, messages: ReadonlyArray<HistMessage>): void;
}

function parseFiniteSeq(raw: string | undefined): number | null {
  if (raw === undefined || raw === "") return null;
  const n = Number(raw);
  return Number.isInteger(n) && n >= 0 ? n : null;
}

function parseFiniteExitCode(raw: string | undefined): number | null {
  if (raw === undefined || raw === "") return null;
  const n = Number(raw);
  return Number.isFinite(n) ? n : null;
}

function getMessageRunId(m: HistMessage): string | null {
  const raw = (m as { runId?: unknown }).runId;
  return typeof raw === "string" && raw.length > 0 ? raw : null;
}

function matchesCompletedCardStatus(m: HistMessage, card: LiveShellCardInfo): boolean {
  if (m.kind !== "shell") return false;
  if (card.state === "exited") {
    if (m.status !== "complete" && m.status !== "failed") return false;
    return card.exitCode === m.exitCode;
  }
  if (card.state === "aborted") {
    return m.status === "interrupted" && m.exitCode === null;
  }
  return false;
}

function inspectLiveShellCard(
  cardEl: HTMLElement,
  trackedRun?: TrackedShellRun,
): LiveShellCardInfo {
  const statusEl = cardEl.querySelector<HTMLElement>(".shell-status");
  const sessionId = trackedRun?.sessionId ?? (cardEl.dataset.sessionId || null);
  const runId = trackedRun?.runId ?? (cardEl.dataset.runId || null);
  const explicitSeq = parseFiniteSeq(cardEl.dataset.seq);
  const state = trackedRun ? "running" : (statusEl?.dataset.state ?? null);
  const exitCode = state === "running" ? null : parseFiniteExitCode(statusEl?.dataset.exitCode);
  const domCmd = cardEl.querySelector<HTMLElement>(".shell-head .cmd")?.textContent ?? "";
  const command = trackedRun ? trackedRun.command || domCmd : domCmd;
  return {
    cardEl,
    sessionId,
    runId,
    explicitSeq,
    state,
    exitCode,
    command,
  };
}

function maxSeqOf(messages: ReadonlyArray<HistMessage>): number {
  let maxSeq = 0;
  for (const m of messages) {
    if (m.seq > maxSeq) {
      maxSeq = m.seq;
    }
  }
  return maxSeq;
}

/**
 * 履歴の全描画経路（`historyView` / `ui.renderThreadMessages`）で共有する
 * ライブシェルカードと履歴メッセージの重複調停器。
 *
 * - 完了済みライブカードは、描画対象の履歴に該当項目が含まれる場合だけ
 *   `data-shell-ui` を外して履歴側へ置き換え、それ以外（初回取得後に完了し
 *   `hist.more` には含まれないカードなど）は保持する。
 * - 実行中シェル履歴は、選択中セッションに存在する実行中ライブカードと対応を
 *   明確に判別できるものだけを除外し、別セッション・別実行・対応不明の履歴は残す。
 */
export function createShellHistoryReconciler(
  options: ShellHistoryReconcilerOptions,
): ShellHistoryReconciler {
  const { threadEl, getShellUi } = options;
  const knownMaxSeqBySession = new Map<string, number>();
  const cardMeta = new WeakMap<HTMLElement, CardReconcileMeta>();
  const knownLiveCards = new Set<HTMLElement>();

  function noteSessionLoaded(sessionId: string | null, messages: ReadonlyArray<HistMessage>): void {
    if (!sessionId) return;
    const prev = knownMaxSeqBySession.get(sessionId) ?? 0;
    const maxSeq = maxSeqOf(messages);
    if (maxSeq > prev) {
      knownMaxSeqBySession.set(sessionId, maxSeq);
    }
  }

  function detachCard(cardEl: HTMLElement): void {
    delete cardEl.dataset.shellUi;
    knownLiveCards.delete(cardEl);
  }

  function reconcileForRender(
    messages: ReadonlyArray<HistMessage>,
    sessionId?: string | null,
  ): HistMessage[] {
    const activeSession = sessionId ?? null;
    const trackedRuns = getShellUi?.()?.getTrackedRuns?.() ?? [];
    const trackedByEl = new Map<HTMLElement, TrackedShellRun>();
    for (const run of trackedRuns) {
      trackedByEl.set(run.cardEl, run);
    }

    const candidateEls = new Set<HTMLElement>();
    if (threadEl) {
      for (const el of Array.from(threadEl.querySelectorAll<HTMLElement>('[data-shell-ui="1"]'))) {
        candidateEls.add(el);
      }
    }
    for (const el of Array.from(knownLiveCards)) {
      if (el.dataset.shellUi === "1") {
        candidateEls.add(el);
      } else {
        knownLiveCards.delete(el);
      }
    }
    for (const run of trackedRuns) {
      candidateEls.add(run.cardEl);
    }

    if (!activeSession) {
      for (const el of candidateEls) {
        const info = inspectLiveShellCard(el, trackedByEl.get(el));
        if (info.state !== "running") {
          detachCard(el);
        }
      }
      return messages.slice();
    }

    const prevMaxSeq = knownMaxSeqBySession.get(activeSession) ?? 0;
    const completedCards: LiveShellCardInfo[] = [];
    const runningCards: LiveShellCardInfo[] = [];

    for (const el of candidateEls) {
      const info = inspectLiveShellCard(el, trackedByEl.get(el));
      if (info.sessionId && info.sessionId !== activeSession) {
        if (info.state !== "running") {
          detachCard(el);
        }
        continue;
      }
      if (!info.sessionId) {
        continue;
      }

      if (el.dataset.shellUi === "1") {
        knownLiveCards.add(el);
      }

      let meta = cardMeta.get(el);
      if (!meta) {
        meta = { baselineMaxSeq: prevMaxSeq, matchedSeq: info.explicitSeq };
        cardMeta.set(el, meta);
      } else if (info.explicitSeq !== null) {
        meta.matchedSeq = info.explicitSeq;
      }

      if (info.state === "running") {
        runningCards.push(info);
      } else if (info.state === "exited" || info.state === "aborted") {
        completedCards.push(info);
      }
    }

    const usedCompletedSeqs = new Set<number>();
    const suppressedRunningSeqs = new Set<number>();

    // 1) 完了済みライブカード: 描画対象の履歴に対応項目がある場合のみ切り離す
    for (const card of completedCards) {
      const meta = cardMeta.get(card.cardEl)!;

      if (meta.matchedSeq !== null) {
        const matched = messages.find((m) => m.seq === meta.matchedSeq);
        if (matched && matched.kind === "shell") {
          if (matchesCompletedCardStatus(matched, card)) {
            detachCard(card.cardEl);
            usedCompletedSeqs.add(matched.seq);
          } else if (matched.status === "running") {
            // 履歴側がまだ古い running のままなら完了済みライブカードを残し重複を防ぐ
            suppressedRunningSeqs.add(matched.seq);
          }
        }
        continue;
      }

      if (card.runId !== null) {
        const matched = messages.find((m) => getMessageRunId(m) === card.runId);
        if (matched && matched.kind === "shell") {
          if (matchesCompletedCardStatus(matched, card)) {
            detachCard(card.cardEl);
            usedCompletedSeqs.add(matched.seq);
          } else if (matched.status === "running") {
            suppressedRunningSeqs.add(matched.seq);
          }
          continue;
        }
      }

      if (card.command.length === 0) {
        continue;
      }

      const candidates = messages.filter(
        (m) =>
          !usedCompletedSeqs.has(m.seq) &&
          m.seq > meta.baselineMaxSeq &&
          getMessageRunId(m) === null &&
          m.kind === "shell" &&
          m.content === card.command &&
          matchesCompletedCardStatus(m, card),
      );
      if (candidates.length > 0) {
        detachCard(card.cardEl);
        usedCompletedSeqs.add(candidates[0].seq);
      }
    }

    // 2) 実行中ライブカード: 選択中セッションで対応を明確に判別できる実行中履歴だけを除外する
    for (const card of runningCards) {
      const meta = cardMeta.get(card.cardEl)!;

      if (meta.matchedSeq !== null) {
        const matched = messages.find((m) => m.seq === meta.matchedSeq);
        if (matched && matched.kind === "shell" && matched.status === "running") {
          suppressedRunningSeqs.add(matched.seq);
        }
        continue;
      }

      if (card.runId !== null) {
        const matched = messages.find((m) => getMessageRunId(m) === card.runId);
        if (matched) {
          if (matched.kind === "shell" && matched.status === "running") {
            suppressedRunningSeqs.add(matched.seq);
            meta.matchedSeq = matched.seq;
          }
          continue;
        }
      }

      if (card.command.length === 0) {
        continue;
      }

      const candidates = messages.filter(
        (m) =>
          !suppressedRunningSeqs.has(m.seq) &&
          m.seq > meta.baselineMaxSeq &&
          getMessageRunId(m) === null &&
          m.kind === "shell" &&
          m.status === "running" &&
          m.content === card.command,
      );
      // 同一コマンドが複数実行中などで対応を一意に判別できない履歴は残す
      if (candidates.length === 1) {
        suppressedRunningSeqs.add(candidates[0].seq);
        meta.matchedSeq = candidates[0].seq;
      }
    }

    noteSessionLoaded(activeSession, messages);

    if (suppressedRunningSeqs.size === 0) {
      return messages.slice();
    }
    return messages.filter((m) => !suppressedRunningSeqs.has(m.seq));
  }

  return {
    reconcileForRender,
    noteSessionLoaded,
  };
}

/**
 * 履歴描画の直前に、完了済みライブシェルカードの `data-shell-ui` 属性を外す。
 *
 * `messages` が渡された場合は描画対象の履歴に対応項目がある完了済みカードだけを
 * 切り離し、初回履歴取得後に完了したカードなど履歴に含まれないカードは保持する。
 * 実行中（`data-state="running"`）のカードは残し、重複回避用にコマンドを返す。
 */
export function detachCompletedShellCards(
  threadEl: HTMLElement | null,
  activeSessionId?: string | null,
  messages?: ReadonlyArray<HistMessage>,
): string[] {
  const runningCommands: string[] = [];
  if (!threadEl) return runningCommands;

  const usedSeqs = new Set<number>();
  const cards = threadEl.querySelectorAll<HTMLElement>('[data-shell-ui="1"]');
  for (const card of Array.from(cards)) {
    const info = inspectLiveShellCard(card);
    const sameSession =
      !activeSessionId || !info.sessionId || info.sessionId === activeSessionId;
    if (info.state === "running" && sameSession) {
      if (info.command.length > 0) {
        runningCommands.push(info.command);
      }
      continue;
    }
    if (!sameSession) {
      delete card.dataset.shellUi;
      continue;
    }
    if (messages === undefined) {
      delete card.dataset.shellUi;
      continue;
    }
    if (info.state !== "exited" && info.state !== "aborted") {
      continue;
    }
    const matched = messages.find((m) => {
      if (usedSeqs.has(m.seq)) return false;
      if (info.explicitSeq !== null) {
        return m.seq === info.explicitSeq && matchesCompletedCardStatus(m, info);
      }
      if (info.runId !== null && getMessageRunId(m) !== null) {
        return getMessageRunId(m) === info.runId && matchesCompletedCardStatus(m, info);
      }
      if (info.command.length === 0) return false;
      return m.content === info.command && matchesCompletedCardStatus(m, info);
    });
    if (matched) {
      usedSeqs.add(matched.seq);
      delete card.dataset.shellUi;
    }
  }
  return runningCommands;
}

/**
 * `historyView` などの描画リスナーより先に登録し、`hist.load` / `hist.more` 応答に
 * 対応する完了済みライブシェルカードだけを切り離して MutationObserver による重複復元を防ぐ。
 */
export function prepareHistoryContainer(
  client: Pick<BridgeTransport, "onMessage" | "onHistoryReload">,
  threadEl: HTMLElement | null,
  getActiveSessionId?: () => string | null,
): () => void {
  if (!threadEl) {
    return () => {};
  }
  const unsubMessage = client.onMessage((env) => {
    if (
      (env.type === "hist.load" || env.type === "hist.more") &&
      !env.error &&
      isHistLoadResponse(env.data)
    ) {
      detachCompletedShellCards(threadEl, getActiveSessionId?.(), env.data.messages);
    }
  });
  return () => {
    unsubMessage();
  };
}

function normalizeProviders(res: AiProvidersResponse | null): AiProvidersResponse {
  return {
    providers: res && Array.isArray(res.providers) ? res.providers : [],
    customApis: res && Array.isArray(res.customApis) ? res.customApis : [],
  };
}

function normalizeUsage(res: AiUsageResponse | null): AiUsageResponse {
  const providers = res && Array.isArray(res.providers) ? res.providers : [];
  return {
    providers: providers.map((p) => ({
      ...p,
      windows: Array.isArray(p.windows) ? p.windows : [],
    })),
  };
}

/** `issue.*` はホストが GitHub を何度か呼ぶ（1 回 20 秒まで）ので長めに待つ */
export const ISSUE_REQUEST_TIMEOUT_MS = 90_000;

function defaultTimeoutForRequest(type: string): number {
  if (type.startsWith("issue.")) return ISSUE_REQUEST_TIMEOUT_MS;
  return DEFAULT_REQUEST_TIMEOUT_MS;
}

function normalizeIssue<T extends IssueSummary>(issue: T): T {
  return {
    ...issue,
    kind: issue.kind === "pull" ? "pull" : "issue",
    labels: Array.isArray(issue.labels) ? issue.labels : [],
    assignees: Array.isArray(issue.assignees) ? issue.assignees : [],
  };
}

function normalizeIssueList(res: IssueListResponse | null): IssueListResponse {
  const issues = res && Array.isArray(res.issues) ? res.issues : [];
  return {
    issues: issues.map(normalizeIssue),
    totalCount: typeof res?.totalCount === "number" ? res.totalCount : issues.length,
    hasMore: Boolean(res?.hasMore),
  };
}

function normalizeIssueGet(res: IssueGetResponse | null): IssueGetResponse {
  if (!res || !res.issue) throw new Error("issue.get: no issue");
  return {
    issue: normalizeIssue({ ...res.issue, body: typeof res.issue.body === "string" ? res.issue.body : "" }),
    comments: Array.isArray(res.comments) ? res.comments : [],
    commentsTruncated: Boolean(res.commentsTruncated),
    pull: res.pull ? normalizePull(res.pull) : null,
  };
}

function normalizePull(p: PullDetail): PullDetail {
  const arr = <T>(v: T[] | null | undefined): T[] => (Array.isArray(v) ? v : []);
  return {
    ...p,
    requestedReviewers: arr(p.requestedReviewers),
    files: arr(p.files).map((f) => ({ ...f, patch: typeof f.patch === "string" ? f.patch : "" })),
    reviews: arr(p.reviews),
    filesTruncated: Boolean(p.filesTruncated),
  };
}

/**
 * `ConnClient`（send / onMessage）を `UiClient`（Promise ベース）へ変換するアダプタ。
 *
 * `listFiles` / `readFile` は M4 で実装予定のため未結線（`undefined`）のままにする。
 */
export function createUiClient(
  client: Pick<BridgeTransport, "send" | "onMessage">,
  options: CreateUiClientOptions = {},
): BridgeUiClient {
  const configuredTimeoutMs = options.timeoutMs;
  const scheduler = options.scheduler ?? defaultScheduler();
  const pending = new Map<string, PendingEntry>();
  const trackedHistLoadRefs = new Set<string>();
  let disposed = false;

  const loginListeners = new Set<(ev: AiLoginStepEvent) => void>();

  const unsubscribe = client.onMessage((env) => {
    if (disposed) return;
    if (env.type === "ai.login.step" && !env.ref) {
      const ev = env.data as AiLoginStepEvent | null;
      if (ev && typeof ev.loginId === "string" && ev.step && typeof ev.step === "object") {
        for (const fn of loginListeners) fn(ev);
      }
      return;
    }
    if (!env.ref) return;
    const entry = pending.get(env.ref);
    if (!entry) return;

    pending.delete(env.ref);
    if (entry.timer !== null) {
      scheduler.clearTimeout(entry.timer);
    }
    if (trackedHistLoadRefs.has(env.ref)) {
      const refToClean = env.ref;
      queueMicrotask(() => {
        trackedHistLoadRefs.delete(refToClean);
      });
    }

    if (env.error) {
      entry.reject(new BridgeError(env.error));
      return;
    }
    entry.resolve(env.data);
  });

  function sendRequest<T>(
    type: string,
    data: unknown,
    trackAsHistLoad = false,
    reqOptions?: RequestOptions,
  ): Promise<T> {
    if (disposed) {
      return Promise.reject(new Error("Bridge client disposed"));
    }
    const reqId = client.send(type, data);
    if (reqId === null) {
      return Promise.reject(new Error(`Cannot send ${type}: disconnected`));
    }

    if (trackAsHistLoad) {
      trackedHistLoadRefs.add(reqId);
    }

    const effectiveTimeoutMs =
      reqOptions?.timeoutMs ?? configuredTimeoutMs ?? defaultTimeoutForRequest(type);

    return new Promise<T>((resolve, reject) => {
      let timer: unknown = null;
      if (effectiveTimeoutMs > 0) {
        timer = scheduler.setTimeout(() => {
          const entry = pending.get(reqId);
          if (!entry) return;
          pending.delete(reqId);
          trackedHistLoadRefs.delete(reqId);
          entry.reject(new Error(`Request timed out: ${type}`));
        }, effectiveTimeoutMs);
      }

      pending.set(reqId, {
        resolve: resolve as (value: unknown) => void,
        reject,
        timer,
      });
    });
  }

  return {
    request<T = unknown>(type: string, data: unknown, reqOptions?: RequestOptions): Promise<T> {
      return sendRequest<T>(type, data, false, reqOptions);
    },

    async listProviders(harness: HarnessKind): Promise<AiProvidersResponse> {
      return normalizeProviders(await sendRequest<AiProvidersResponse | null>("ai.providers", { harness }));
    },

    async saveProvider(req: AiProviderSave): Promise<AiProvidersResponse> {
      return normalizeProviders(await sendRequest<AiProvidersResponse | null>("ai.provider.save", req));
    },

    async deleteProvider(req: AiProviderDelete): Promise<AiProvidersResponse> {
      return normalizeProviders(await sendRequest<AiProvidersResponse | null>("ai.provider.delete", req));
    },

    async startLogin(req: AiLoginStart): Promise<string> {
      const res = await sendRequest<AiLoginStartResponse | null>("ai.login.start", req);
      if (!res || typeof res.loginId !== "string") throw new Error("ai.login.start: no loginId");
      return res.loginId;
    },

    async answerLogin(req: AiLoginAnswer): Promise<void> {
      await sendRequest<unknown>("ai.login.answer", req);
    },

    async cancelLogin(loginId: string): Promise<void> {
      await sendRequest<unknown>("ai.login.cancel", { loginId });
    },

    onLoginStep(listener: (ev: AiLoginStepEvent) => void): () => void {
      loginListeners.add(listener);
      return () => loginListeners.delete(listener);
    },

    async getUsage(req: AiUsage = {}): Promise<AiUsageResponse> {
      return normalizeUsage(await sendRequest<AiUsageResponse | null>("ai.usage", req));
    },

    async listIssues(req: IssueList): Promise<IssueListResponse> {
      return normalizeIssueList(await sendRequest<IssueListResponse | null>("issue.list", req));
    },

    async getIssue(req: IssueGet): Promise<IssueGetResponse> {
      return normalizeIssueGet(await sendRequest<IssueGetResponse | null>("issue.get", req));
    },

    async createIssue(req: IssueCreate): Promise<IssueCreateResponse> {
      const res = await sendRequest<IssueCreateResponse | null>("issue.create", req);
      if (!res?.issue) throw new Error("issue.create: no issue");
      return { issue: normalizeIssue(res.issue) };
    },

    async commentIssue(req: IssueCommentCreate): Promise<IssueCommentResponse> {
      const res = await sendRequest<IssueCommentResponse | null>("issue.comment", req);
      if (!res?.comment) throw new Error("issue.comment: no comment");
      return res;
    },

    async listAssignable(req: IssueAssignable): Promise<IssueAssignableResponse> {
      const res = await sendRequest<IssueAssignableResponse | null>("issue.assignable", req);
      return { logins: Array.isArray(res?.logins) ? res.logins : [] };
    },

    async setAssignees(req: IssueSetAssignees): Promise<IssueSetAssigneesResponse> {
      const res = await sendRequest<IssueSetAssigneesResponse | null>("issue.setAssignees", req);
      return { assignees: Array.isArray(res?.assignees) ? res.assignees : [] };
    },

    async listRepos(): Promise<RepoInfo[]> {
      const res = await sendRequest<RepoListResponse | null>("repo.list", {});
      return res && Array.isArray(res.repos) ? res.repos : [];
    },

    addRepo(req: RepoAdd): Promise<RepoAddResponse> {
      return sendRequest<RepoAddResponse>("repo.add", req);
    },

    async deleteRepo(req: RepoDelete): Promise<void> {
      await sendRequest<unknown>("repo.delete", req);
    },

    async listWorktrees(repoId: string): Promise<WorktreeInfo[]> {
      const payload: TreeList = { repoId };
      const res = await sendRequest<TreeListResponse | null>("tree.list", payload);
      return res && Array.isArray(res.worktrees) ? res.worktrees : [];
    },

    createWorktree(req: TreeCreate): Promise<WorktreeInfo> {
      return sendRequest<WorktreeInfo>("tree.create", req);
    },

    async deleteWorktree(req: TreeDelete): Promise<void> {
      await sendRequest<unknown>("tree.delete", req);
    },

    async loadThread(sessionId: string): Promise<HistMessage[]> {
      const payload: HistLoad = { sessionId };
      const res = await sendRequest<HistLoadResponse | null>("hist.load", payload, true);
      return res && Array.isArray(res.messages) ? sortAscendingUnique(res.messages) : [];
    },

    getPendingCount(): number {
      return pending.size;
    },

    consumeTrackedHistLoadRef(ref: string): boolean {
      return trackedHistLoadRefs.delete(ref);
    },

    dispose(): void {
      if (disposed) return;
      disposed = true;
      unsubscribe();
      loginListeners.clear();
      const entries = Array.from(pending.values());
      pending.clear();
      trackedHistLoadRefs.clear();
      for (const entry of entries) {
        if (entry.timer !== null) {
          scheduler.clearTimeout(entry.timer);
        }
        entry.reject(new Error("Bridge client disposed"));
      }
    },
  };
}

function findRepoNameFromDom(repoId: string): string | null {
  if (typeof document === "undefined") return null;
  const buttons = document.querySelectorAll<HTMLElement>("[data-toggle]");
  for (const btn of Array.from(buttons)) {
    if (btn.dataset.toggle === repoId) {
      const name = btn.querySelector<HTMLElement>(".project-name")?.textContent?.trim();
      if (name) return name;
    }
  }
  return null;
}

/**
 * `ConnClient` / `ConnStore` と `UiController` / `HistoryViewController` / `ShellUiController` の
 * イベント・コールバックを一元結線する。
 */
export function bindUiBridge(options: BindUiBridgeOptions): UiBridgeController {
  const { client, ui, uiClient, store } = options;
  const manageThread = options.manageThread ?? true;
  const hostLabel = options.hostLabel ?? "";
  const fetchReposOnWelcome = options.fetchReposOnWelcome ?? true;
  const threadEl =
    options.threadEl !== undefined
      ? options.threadEl
      : typeof document !== "undefined"
        ? document.getElementById("thread")
        : null;
  const localStorageRef =
    options.localStorage ?? (typeof globalThis !== "undefined" ? globalThis.localStorage : undefined);
  const sessionStorageRef =
    options.sessionStorage ??
    (typeof globalThis !== "undefined" ? globalThis.sessionStorage : undefined);

  let historyView: HistoryViewController | null = options.historyView ?? null;
  let shellUi: ShellUiController | null = options.shellUi ?? null;
  let chatUi: ChatUiController | null = options.chatUi ?? null;
  let filesUi: FilesUiController | null = options.filesUi ?? null;
  let activeSessionId: string | null = null;
  let threadMessages: HistMessage[] = [];
  let lastConnected: boolean | null = null;
  let externalReloadHandledInTurn = false;
  let disposed = false;
  const repoNames = new Map<string, string>();
  const repoHarnesses = new Map<string, HarnessKind>();

  const reconciler = createShellHistoryReconciler({
    threadEl,
    getShellUi: () => shellUi,
  });

  function reconcileMessages(
    messages: ReadonlyArray<HistMessage>,
    sessionId: string | null,
  ): HistMessage[] {
    const shellReconciled = reconciler.reconcileForRender(messages, sessionId);
    if (!chatUi || !sessionId || sessionId !== activeSessionId) {
      return shellReconciled;
    }
    const activeChatRunId = chatUi.getActiveRunId();
    if (!activeChatRunId) {
      return shellReconciled;
    }
    // 実行中のライブチャットカードがある間、履歴の running assistant との重複を避ける
    if (threadEl && shellReconciled.some((m) => m.kind === "chat" && m.role === "user")) {
      for (const el of Array.from(threadEl.querySelectorAll<HTMLElement>('[data-chat-live-user="1"]'))) {
        el.remove();
      }
    }
    return shellReconciled.filter(
      (m) =>
        !((m.kind === "chat" || m.kind === "compact") && m.role === "assistant" && m.status === "running"),
    );
  }

  function attachHistoryView(view: HistoryViewController | null): void {
    view?.setPrepareRender?.((messages, ctx) =>
      reconcileMessages(messages, ctx.sessionId),
    );
  }

  attachHistoryView(historyView);

  function rememberRepos(repos: ReadonlyArray<RepoInfo>): void {
    repoNames.clear();
    repoHarnesses.clear();
    for (const repo of repos) {
      repoNames.set(repo.repoId, repo.name);
      repoHarnesses.set(repo.repoId, repo.harness);
    }
  }

  function resolveWorktreeCwd(repoId: string, branch: string): string {
    const name = repoNames.get(repoId) ?? findRepoNameFromDom(repoId);
    return name ? `${name}/${branch}` : branch;
  }

  function syncConnected(next: boolean): void {
    if (lastConnected === next) return;
    lastConnected = next;
    ui.setConnected(next, hostLabel);
    filesUi?.setConnected(next);
  }

  function renderHistoryToUi(nextMessages: HistMessage[]): void {
    const filtered = reconcileMessages(nextMessages, activeSessionId);
    ui.renderThreadMessages(filtered);
  }

  const unsubStore = store?.subscribe((state) => {
    if (disposed) return;
    syncConnected(state.phase === "connected");
  });

  const unsubReload = client.onHistoryReload?.((reloadSessionId, _reason, requestId) => {
    if (disposed) return;
    if (reloadSessionId && reloadSessionId === activeSessionId && requestId !== null) {
      externalReloadHandledInTurn = true;
    }
  });

  const unsubMessage = client.onMessage((env) => {
    if (disposed) return;

    if (env.type === "conn.welcome") {
      externalReloadHandledInTurn = false;
      syncConnected(true);
      if (fetchReposOnWelcome && uiClient?.listRepos) {
        void uiClient
          .listRepos()
          .then((repos) => {
            if (disposed) return;
            rememberRepos(repos);
            ui.handleRepoChanged(repos);
          })
          .catch(() => {
            // 切断・タイムアウト時は画面を壊さない
          });
      }
      return;
    }

    if (env.type === "conn.deny") {
      syncConnected(false);
      return;
    }

    if (env.type === "repo.changed") {
      if (isRepoChanged(env.data)) {
        rememberRepos(env.data.repos);
        ui.handleRepoChanged(env.data.repos);
      }
      return;
    }

    if (env.type === "repo.cloneProgress") {
      if (isRepoCloneProgress(env.data)) {
        ui.handleCloneProgress(env.data);
      }
      return;
    }

    if (!manageThread) {
      return;
    }

    if (env.type === "hist.load") {
      externalReloadHandledInTurn = false;
      if (env.ref && uiClient?.consumeTrackedHistLoadRef(env.ref)) {
        if (!env.error && isHistLoadResponse(env.data)) {
          threadMessages = sortAscendingUnique(env.data.messages);
          reconciler.noteSessionLoaded(activeSessionId, threadMessages);
        }
        return;
      }
      if (!env.error && isHistLoadResponse(env.data)) {
        threadMessages = sortAscendingUnique(env.data.messages);
        renderHistoryToUi(threadMessages);
      }
      return;
    }

    if (env.type === "hist.more") {
      if (!env.error && isHistLoadResponse(env.data)) {
        threadMessages = mergeOlderMessages(env.data.messages, threadMessages);
        renderHistoryToUi(threadMessages);
      }
      return;
    }

    if (env.error?.code === "SEQ_TOO_OLD") {
      if (externalReloadHandledInTurn) {
        externalReloadHandledInTurn = false;
        return;
      }
      if (activeSessionId) {
        const payload: HistLoad = { sessionId: activeSessionId };
        client.send("hist.load", payload);
      }
    }
  });

  function handleSelectSession(sessionId: string | null, repoId: string, branch: string): void {
    activeSessionId = sessionId;
    threadMessages = [];
    client.setActiveSession(sessionId);

    if (historyView) {
      if (sessionId) {
        historyView.load(sessionId);
      } else {
        historyView.clear();
      }
    }

    if (shellUi) {
      const cwd = sessionId ? resolveWorktreeCwd(repoId, branch) : "";
      shellUi.setSession(sessionId, cwd);
    }

    if (chatUi) {
      const repoHarness = repoHarnesses.get(repoId) ?? ui.getActiveRepoHarness?.() ?? null;
      chatUi.setSession(sessionId, repoHarness);
    }

    if (filesUi) {
      filesUi.setSession(sessionId);
    }
  }

  function handleForgetToken(): void {
    if (localStorageRef && sessionStorageRef) {
      clearSavedToken({
        localStorage: localStorageRef,
        sessionStorage: sessionStorageRef,
      });
    }
    if (client.forgetToken) {
      client.forgetToken();
    } else {
      client.disconnect();
    }
  }

  return {
    handleSelectSession,
    handleForgetToken,
    setShellUi(next) {
      shellUi = next;
    },
    setChatUi(next) {
      chatUi = next;
    },
    setFilesUi(next) {
      filesUi = next;
    },
    setHistoryView(next) {
      if (historyView && historyView !== next) {
        historyView.setPrepareRender?.(null);
      }
      historyView = next;
      attachHistoryView(historyView);
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      historyView?.setPrepareRender?.(null);
      unsubMessage();
      unsubReload?.();
      unsubStore?.();
    },
  };
}
