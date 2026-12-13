import type { AiSigninStatusResponse, ChatChunk, ChatDone, ConnWelcome, ErrorCode } from "../protocol.gen";

/** チャットが受け取るデータの形の確かめ。 */

export function isSigninErrorCode(code: ErrorCode | null | undefined): boolean {
  return code === "HARNESS_NOT_SIGNED_IN" || code === "HARNESS_UNAVAILABLE";
}

export function isAiSigninStatusData(data: unknown): data is AiSigninStatusResponse {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return Array.isArray(rec.statuses);
}

export function isConnWelcomeData(data: unknown): data is ConnWelcome {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return Array.isArray(rec.capabilities) && Array.isArray(rec.activeRuns);
}

export function isChatChunkData(data: unknown): data is ChatChunk {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return (
    typeof rec.sessionId === "string" &&
    typeof rec.runId === "string" &&
    Boolean(rec.part && typeof rec.part === "object")
  );
}

export function isChatDoneData(data: unknown): data is ChatDone {
  if (!data || typeof data !== "object") return false;
  const rec = data as Record<string, unknown>;
  return (
    typeof rec.sessionId === "string" &&
    typeof rec.runId === "string" &&
    (rec.status === "completed" || rec.status === "aborted" || rec.status === "failed")
  );
}

export function parsePositiveSeq(raw: string | undefined): number | null {
  if (!raw) return null;
  const n = Number(raw);
  return Number.isInteger(n) && n >= 1 ? n : null;
}
