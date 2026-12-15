import type { Lang } from "../core";
import type {
  AiCommand,
  AiLoginAnswer,
  AiLoginStart,
  AiLoginStepEvent,
  AiProviderDelete,
  AiProviderSave,
  AiProvidersResponse,
  AiUsage,
  AiUsageResponse,
  FileEntry,
  FileReadResponse,
  HarnessKind,
  HistMessage,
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
  RepoAdd,
  RepoAddResponse,
  RepoCloneProgress,
  RepoDelete,
  RepoInfo,
  TreeCreate,
  TreeDelete,
  WorktreeInfo,
} from "../protocol.gen";

export type ThemeMode = "light" | "dark" | "system";

export interface UiSettings {
  lang: Lang;
  theme: ThemeMode;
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
  listProviders?: (harness: HarnessKind) => Promise<AiProvidersResponse>;
  saveProvider?: (req: AiProviderSave) => Promise<AiProvidersResponse>;
  deleteProvider?: (req: AiProviderDelete) => Promise<AiProvidersResponse>;
  /** アカウントでのログインを始め、loginId を返す */
  startLogin?: (req: AiLoginStart) => Promise<string>;
  answerLogin?: (req: AiLoginAnswer) => Promise<void>;
  cancelLogin?: (loginId: string) => Promise<void>;
  /** `ai.login.step` を受け取る。戻り値で受け取りをやめる */
  onLoginStep?: (listener: (ev: AiLoginStepEvent) => void) => () => void;
  /** 登録済みプロバイダーの使用量を取得する */
  getUsage?: (req?: AiUsage) => Promise<AiUsageResponse>;
  /** リポジトリの GitHub の Issue の一覧（1 ページ） */
  listIssues?: (req: IssueList) => Promise<IssueListResponse>;
  /** Issue の本文とコメント（プルリクエストならファイルとレビューも） */
  getIssue?: (req: IssueGet) => Promise<IssueGetResponse>;
  /** Issue を起票する */
  createIssue?: (req: IssueCreate) => Promise<IssueCreateResponse>;
  /** Issue・プルリクエストにコメントする */
  commentIssue?: (req: IssueCommentCreate) => Promise<IssueCommentResponse>;
  /** 担当にできる人 */
  listAssignable?: (req: IssueAssignable) => Promise<IssueAssignableResponse>;
  /** 担当者を置き換える */
  setAssignees?: (req: IssueSetAssignees) => Promise<IssueSetAssigneesResponse>;
}

export interface UiOptions {
  client?: UiClient;
  manageThread?: boolean;
  manageFiles?: boolean;
  onOpenFile?: (path: string) => void;
  onSelectSession?: (sessionId: string | null, repoId: string, branch: string) => void;
  onSend?: (text: string) => void;
  onLangChange?: (lang: Lang) => void;
  onForgetToken?: () => void;
  /** ホストで使えるハーネス（プロバイダーの登録先）。省略時は登録できない */
  getHarnesses?: () => ReadonlyArray<HarnessKind>;
  /** プロバイダーを登録・削除したとき（モデルの一覧を取り直す） */
  onProvidersChanged?: () => void;
}

/** 入力中のスラッシュコマンドの補完候補 */
export interface SlashSuggestion {
  insertText: string;
  label: string;
  detail: string;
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
  /** SCR-018 Issue のページを開く。repoId を渡すとそのリポジトリに絞る（null ならすべて） */
  openIssuesPage: (repoId?: string | null) => void;
  closeIssuesPage: () => void;
  openSettingsModal: (opener?: HTMLElement | null, tab?: "general" | "providers" | "usage") => void;
  /** `/` 始まりの入力を設定として処理し、案内文を返す。対象外なら null */
  handleSlashCommand: (text: string) => string | null;
  /** 入力中のスラッシュコマンドの補完候補（コマンド名と、その引数） */
  getSlashSuggestions: (text: string) => SlashSuggestion[];
  /** ハーネス側で使えるスラッシュコマンド（候補表示と送信の素通し用） */
  setHarnessSlashCommands: (commands: ReadonlyArray<AiCommand>) => void;
  closeModal: () => void;
  setSidebarCollapsed: (collapsed: boolean) => void;
  setFilesOpen: (open: boolean) => void;
  shouldSend: (e: KeyboardEvent) => boolean;
  destroy: () => void;
}
