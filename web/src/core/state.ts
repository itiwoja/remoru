import type { Lang } from "./i18n";
import type { ConnWelcome, ErrorCode, HostStatus } from "../protocol.gen";

export type ConnPhase =
  | "unregistered"
  | "connecting"
  | "connected"
  | "disconnected"
  | "superseded";

export interface ConnState {
  phase: ConnPhase;
  lastSeq: number;
  hasConnectedOnce: boolean;
  autoConnecting: boolean;
  reconnecting: boolean;
  welcome: ConnWelcome | null;
  hostStatus: HostStatus | null;
  lastError: ErrorCode | null;
  reloadingHistory: boolean;
  draft: string;
  isPlainHttp: boolean;
  lang: Lang;
  dontRemember: boolean;
}

export type ConnStateListener = (state: Readonly<ConnState>) => void;

export interface ConnStore {
  getState(): Readonly<ConnState>;
  update(patch: Partial<ConnState>): void;
  setDraft(text: string): void;
  setLang(lang: Lang): void;
  subscribe(listener: ConnStateListener): () => void;
}

export function createConnStore(initial: Partial<ConnState> = {}): ConnStore {
  let state: ConnState = {
    phase: "unregistered",
    lastSeq: 0,
    hasConnectedOnce: false,
    autoConnecting: false,
    reconnecting: false,
    welcome: null,
    hostStatus: null,
    lastError: null,
    reloadingHistory: false,
    draft: "",
    isPlainHttp: false,
    lang: "ja",
    dontRemember: false,
    ...initial,
  };

  const listeners = new Set<ConnStateListener>();

  const emit = () => {
    for (const listener of listeners) {
      listener(state);
    }
  };

  return {
    getState() {
      return state;
    },
    update(patch) {
      state = { ...state, ...patch };
      emit();
    },
    setDraft(text) {
      if (state.draft === text) return;
      state = { ...state, draft: text };
      emit();
    },
    setLang(lang) {
      if (state.lang === lang) return;
      state = { ...state, lang };
      emit();
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}
