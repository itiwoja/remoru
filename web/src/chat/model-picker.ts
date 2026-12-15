// ハーネス・モデル・effort の選択。一覧の取得（ai.models）、スレッドごとの保存、メニューの操作と、
// 選んだハーネスで使えるスラッシュコマンドの取得（ai.commands）をまとめて持つ
import { formatHarnessName, type Key, type Lang } from "../core";
import type {
  AiCommand,
  AiCommands,
  AiCommandsResponse,
  AiModel,
  AiModels,
  AiModelsResponse,
  HarnessKind,
} from "../protocol.gen";
import {
  clampEffort,
  defaultEffortOf,
  formatEffortLabel,
  renderModelMenu,
  scrollCheckedModelIntoList,
} from "./effort";
import {
  isHarnessKind,
  readSavedSelections,
  type SavedChatSelection,
  writeSavedSelection,
} from "./storage";

const ALL_HARNESSES: ReadonlyArray<HarnessKind> = ["pi", "claude-code", "antigravity"];

export interface ChatSelection {
  harness: HarnessKind;
  model: string;
  effort: string | null;
}

export interface ModelPickerOptions {
  request<T = unknown>(type: string, data: unknown): Promise<T>;
  effortBtn: HTMLButtonElement;
  effortMenu: HTMLElement;
  modelTextEl: HTMLElement;
  effortTextEl: HTMLElement;
  signal: AbortSignal;
  lang: () => Lang;
  msg: (key: Key) => string;
  isConnected: () => boolean;
  isDisposed: () => boolean;
  /** 起動時のハーネスの一覧（conn.welcome が届く前の既定） */
  getCapabilities: () => HarnessKind[];
  getSessionId: () => string | null;
  getRepoHarness: () => HarnessKind | null;
  /** 選択が変わった（送信ボタンなどを合わせる） */
  onSelectionChange: () => void;
  /** 選んだハーネスで使えるスラッシュコマンド（取り直すたびに呼ぶ） */
  onHarnessCommands: (list: ReadonlyArray<AiCommand>) => void;
}

export interface ModelPicker {
  getSelection(): ChatSelection | null;
  selectedHarness(): HarnessKind | null;
  /** 文言を変えたときなどに描き直す */
  render(): void;
  setOpen(open: boolean): void;
  /** スレッドを切り替えた。保存した選択（無ければリポジトリの既定）で選び直し、一覧を取り直す */
  resetForSession(): void;
  /** conn.welcome が届いた */
  handleWelcome(capabilities: ReadonlyArray<HarnessKind>): void;
  /** モデルの一覧を取り直す（プロバイダーを登録・削除したあと） */
  reload(): void;
}

export function createModelPicker(options: ModelPickerOptions): ModelPicker {
  const { effortBtn, effortMenu, modelTextEl, effortTextEl, signal, msg } = options;

  let capabilities: HarnessKind[] = options.getCapabilities().slice();
  let selectedHarness: HarnessKind | null = null;
  let selectedModel = "";
  let selectedEffort: string | null = null;
  // スライダーをドラッグした直後の click を二重に処理しないための印
  let suppressEffortClick = false;
  const modelsByHarness = new Map<HarnessKind, AiModel[]>();
  // ハーネスごとの ai.models の要求の番号（古い応答を捨てる）
  const modelsReqSeq = new Map<HarnessKind, number>();
  let commandsReqSeq = 0;
  // セッションとハーネスごとに最後に取れたハーネス側コマンド（取り直すあいだも候補を出しておく）
  const commandsBySession = new Map<string, ReadonlyArray<AiCommand>>();
  const commandsKey = (sessionId: string, harness: HarnessKind | null): string =>
    `${sessionId}\u0000${harness ?? ""}`;

  function savedForCurrentSession(): SavedChatSelection | null {
    const sessionId = options.getSessionId();
    return sessionId ? (readSavedSelections()[sessionId] ?? null) : null;
  }

  function availableHarnesses(): HarnessKind[] {
    if (capabilities.length > 0) return capabilities;
    const fromOption = options.getCapabilities();
    if (fromOption.length > 0) return fromOption;
    const repoHarness = options.getRepoHarness();
    if (repoHarness) return [repoHarness];
    return [...ALL_HARNESSES];
  }

  function persistCurrentSelection(): void {
    const sessionId = options.getSessionId();
    if (!sessionId || !selectedHarness || !selectedModel) return;
    writeSavedSelection(sessionId, {
      harness: selectedHarness,
      model: selectedModel,
      effort: selectedEffort,
    });
  }

  function getSelection(): ChatSelection | null {
    if (!selectedHarness || !selectedModel) return null;
    return {
      harness: selectedHarness,
      model: selectedModel,
      effort: selectedEffort,
    };
  }

  function findSelectedModelObj(): AiModel | null {
    if (!selectedHarness) return null;
    const models = modelsByHarness.get(selectedHarness) ?? [];
    return models.find((m) => m.id === selectedModel) ?? null;
  }

  function selectEffort(level: string): void {
    if (level === selectedEffort) return;
    selectedEffort = level;
    persistCurrentSelection();
    render();
  }

  function renderSummary(): void {
    const sepEl = effortBtn.querySelector<HTMLElement>(".sep");
    const modelName = findSelectedModelObj()?.name || selectedModel;
    modelTextEl.textContent = modelName || msg("chat.noModels");
    const modelLabel =
      selectedHarness && selectedModel
        ? `${formatHarnessName(selectedHarness)} · ${modelName}`
        : modelTextEl.textContent;

    if (selectedEffort !== null && selectedModel) {
      effortTextEl.textContent = formatEffortLabel(options.lang(), selectedEffort);
      if (sepEl) sepEl.hidden = false;
      effortBtn.title = `${msg("chat.model")}: ${modelLabel} / ${msg("chat.effort")}: ${effortTextEl.textContent}`;
    } else {
      effortTextEl.textContent = "";
      if (sepEl) sepEl.hidden = true;
      effortBtn.title = `${msg("chat.model")}: ${modelLabel}`;
    }
  }

  function render(): void {
    renderModelMenu(
      effortMenu,
      {
        lang: options.lang(),
        msg,
        harnesses: availableHarnesses(),
        modelsByHarness,
        selectedHarness,
        selectedModel,
        selectedEffort,
        model: findSelectedModelObj(),
      },
      {
        onDragStart() {
          suppressEffortClick = false;
        },
        onDragPreview(level) {
          selectedEffort = level;
        },
        onDragEnd() {
          persistCurrentSelection();
          render();
          // このあと来る click はドラッグのものなので捨てる（来なかったときは時間で戻す）
          suppressEffortClick = true;
          setTimeout(() => {
            suppressEffortClick = false;
          }, 0);
        },
      },
    );
    renderSummary();
  }

  function setOpen(open: boolean): void {
    effortMenu.hidden = !open;
    effortBtn.setAttribute("aria-expanded", String(open));
    if (open) scrollCheckedModelIntoList(effortMenu);
  }

  function applyModelsForHarness(
    harness: HarnessKind,
    models: AiModel[],
    savedForSession: SavedChatSelection | null,
    persist = false,
  ): void {
    modelsByHarness.set(harness, models);
    if (selectedHarness !== harness) {
      // 選んでいたハーネスにモデルが無かった（CLI が無いなど）なら、届いたこちらへ移る
      const current = selectedHarness ? modelsByHarness.get(selectedHarness) : undefined;
      if (!(current && current.length === 0 && models.length > 0)) {
        render();
        return;
      }
      selectedHarness = harness;
      savedForSession = null;
      fetchHarnessCommands();
    }

    if (models.length === 0) {
      // 選んでいたハーネスが使えない（CLI が無いなど）ときは、モデルのあるハーネスへ移る
      const other = availableHarnesses().find(
        (h) => h !== harness && (modelsByHarness.get(h)?.length ?? 0) > 0,
      );
      if (other) {
        selectedHarness = other;
        applyModelsForHarness(other, modelsByHarness.get(other) ?? [], null);
        fetchHarnessCommands();
        return;
      }
      selectedModel = "";
      selectedEffort = null;
      render();
      options.onSelectionChange();
      return;
    }

    let chosenModel = models[0];
    if (savedForSession && savedForSession.harness === harness) {
      const matched = models.find((m) => m.id === savedForSession.model);
      if (matched) chosenModel = matched;
    } else if (selectedModel) {
      const matched = models.find((m) => m.id === selectedModel);
      if (matched) chosenModel = matched;
    }

    selectedModel = chosenModel.id;
    // 保存した effort がこのモデルで使えなければ、Pi と同じ規則で近い段へ寄せる
    const savedEffort =
      savedForSession &&
      savedForSession.harness === harness &&
      savedForSession.model === chosenModel.id
        ? savedForSession.effort
        : null;
    selectedEffort = clampEffort(chosenModel.efforts, savedEffort) ?? defaultEffortOf(chosenModel);

    if (persist) {
      persistCurrentSelection();
    }
    render();
    options.onSelectionChange();
  }

  /** このセッションのワークツリーで使えるハーネス側コマンドを取る（候補表示用） */
  function fetchHarnessCommands(): void {
    const sessionId = options.getSessionId();
    const harness = selectedHarness;
    const key = sessionId ? commandsKey(sessionId, harness) : null;
    const reqSeq = ++commandsReqSeq;
    options.onHarnessCommands((key && commandsBySession.get(key)) || []);
    if (!sessionId || !key || !options.isConnected()) return;
    const payload: AiCommands = harness ? { sessionId, harness } : { sessionId };
    void options
      .request<AiCommandsResponse>("ai.commands", payload)
      .then((res) => {
        if (options.isDisposed() || reqSeq !== commandsReqSeq || sessionId !== options.getSessionId()) {
          return;
        }
        const list = res && Array.isArray(res.commands) ? res.commands : [];
        commandsBySession.set(key, list);
        options.onHarnessCommands(list);
      })
      .catch(() => {
        // 取れなければ前に取れた一覧のまま（無ければ空）
      });
  }

  /** 使えるハーネスすべてのモデルを取り直す（メニューにハーネスごとに並べる） */
  function fetchModels(savedForSession: SavedChatSelection | null, persist = false): void {
    fetchHarnessCommands();
    if (!options.isConnected()) return;
    for (const harness of availableHarnesses()) {
      const reqSeq = (modelsReqSeq.get(harness) ?? 0) + 1;
      modelsReqSeq.set(harness, reqSeq);
      const payload: AiModels = { harness };
      void options
        .request<AiModelsResponse>("ai.models", payload)
        .then((res) => {
          if (options.isDisposed() || reqSeq !== modelsReqSeq.get(harness)) return;
          const list = res && Array.isArray(res.models) ? res.models : [];
          applyModelsForHarness(harness, list, savedForSession, persist);
        })
        .catch(() => {
          if (options.isDisposed() || reqSeq !== modelsReqSeq.get(harness)) return;
          applyModelsForHarness(harness, [], savedForSession, false);
        });
    }
  }

  function resolveInitialHarness(): { harness: HarnessKind | null; saved: SavedChatSelection | null } {
    const harnesses = availableHarnesses();
    const repoHarness = options.getRepoHarness();
    const saved = savedForCurrentSession();
    // ハーネスはメニューでモデルと一緒に選ぶ。スレッドで選んだもの（ブラウザに保存）が先で、
    // 無ければリポジトリの既定のハーネス
    if (saved && (harnesses.length === 0 || harnesses.includes(saved.harness))) {
      return { harness: saved.harness, saved };
    }
    if (repoHarness && (harnesses.length === 0 || harnesses.includes(repoHarness))) {
      return { harness: repoHarness, saved };
    }
    if (harnesses.length > 0) {
      return { harness: harnesses[0], saved };
    }
    return { harness: null, saved };
  }

  // ---------- メニューの操作 ----------
  effortBtn.addEventListener(
    "click",
    (e: MouseEvent) => {
      e.stopPropagation();
      setOpen(Boolean(effortMenu.hidden));
    },
    { signal },
  );

  effortMenu.addEventListener(
    "click",
    (e: MouseEvent) => {
      e.stopPropagation();
      const target = e.target as HTMLElement | null;
      if (!target) return;

      const modelBtn = target.closest<HTMLButtonElement>("[data-model]");
      if (modelBtn?.dataset.model) {
        const nextModelId = modelBtn.dataset.model;
        const nextHarness = isHarnessKind(modelBtn.dataset.harness)
          ? modelBtn.dataset.harness
          : selectedHarness;
        if (nextModelId !== selectedModel || nextHarness !== selectedHarness) {
          const harnessChanged = nextHarness !== selectedHarness;
          selectedHarness = nextHarness;
          selectedModel = nextModelId;
          const mObj = findSelectedModelObj();
          if (!mObj || mObj.efforts.length === 0) {
            selectedEffort = null;
          } else {
            // Pi と同じ規則：いまの effort がこのモデルでも使えれば維持し、使えなければ近い段へ寄せる
            selectedEffort = clampEffort(mObj.efforts, selectedEffort) ?? defaultEffortOf(mObj);
          }
          persistCurrentSelection();
          render();
          options.onSelectionChange();
          // スラッシュコマンドの候補はハーネスごとに違う
          if (harnessChanged) fetchHarnessCommands();
        }
        return;
      }

      const effortItem = target.closest<HTMLButtonElement>("[data-effort]");
      if (effortItem?.dataset.effort) {
        // ドラッグで離した直後の click は捨てる
        if (suppressEffortClick) {
          suppressEffortClick = false;
          return;
        }
        selectEffort(effortItem.dataset.effort);
      }
    },
    { signal },
  );

  // スライダーの上で ← →（Home / End も）で段を切り替える
  effortMenu.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("[data-effort]");
      if (!btn) return;
      const m = findSelectedModelObj();
      if (!m || m.efforts.length === 0) return;
      const cur = Math.max(0, m.efforts.indexOf(selectedEffort ?? ""));
      let nextIdx: number | null = null;
      if (e.key === "ArrowRight") nextIdx = Math.min(m.efforts.length - 1, cur + 1);
      else if (e.key === "ArrowLeft") nextIdx = Math.max(0, cur - 1);
      else if (e.key === "Home") nextIdx = 0;
      else if (e.key === "End") nextIdx = m.efforts.length - 1;
      if (nextIdx === null) return;
      e.preventDefault();
      const next = m.efforts[nextIdx];
      if (!next) return;
      selectEffort(next);
      Array.from(effortMenu.querySelectorAll<HTMLButtonElement>("[data-effort]")).find(
        (b) => b.dataset.effort === next,
      )?.focus();
    },
    { signal },
  );

  // 開いた直後はフォーカスがボタンにあるので、メニューの中だけでなく文書全体で Esc を拾う
  document.addEventListener(
    "keydown",
    (e: KeyboardEvent) => {
      if (e.key !== "Escape" || effortMenu.hidden) return;
      e.stopPropagation();
      setOpen(false);
      effortBtn.focus();
    },
    { capture: true, signal },
  );

  document.addEventListener(
    "click",
    () => {
      if (!effortMenu.hidden) {
        setOpen(false);
      }
    },
    { signal },
  );

  return {
    getSelection,
    selectedHarness: () => selectedHarness,
    render,
    setOpen,
    resetForSession() {
      const resolved = resolveInitialHarness();
      selectedHarness = resolved.harness;
      selectedModel = "";
      selectedEffort = null;

      // 前のスレッドで選んでいたモデルを引き継がないよう、届いている一覧で選び直す
      for (const [h, models] of modelsByHarness) {
        if (h === selectedHarness) applyModelsForHarness(h, models, resolved.saved);
      }
      render();
      fetchModels(resolved.saved);
    },
    handleWelcome(next) {
      capabilities = next.slice();
      if (!selectedHarness || (capabilities.length > 0 && !capabilities.includes(selectedHarness))) {
        const resolved = resolveInitialHarness();
        selectedHarness = resolved.harness;
        fetchModels(resolved.saved);
      } else if (availableHarnesses().some((h) => !modelsByHarness.has(h))) {
        fetchModels(savedForCurrentSession());
      }
      render();
    },
    reload() {
      modelsByHarness.clear();
      fetchModels(savedForCurrentSession());
    },
  };
}
