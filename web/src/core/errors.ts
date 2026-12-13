import type { Key } from "./i18n";
import type { ErrorBody, ErrorCode } from "../protocol.gen";

/**
 * ホストのエラーの扱い：コードから文言のキーを選ぶ、例外から `ErrorBody` を取り出す。
 */

/**
 * 例外（`ErrorBody` そのもの、または `{ error: ErrorBody }`）から `ErrorBody` を取り出す。
 * `details` が無ければ `null` にそろえる。
 */
export function extractErrorBody(err: unknown): ErrorBody | null {
  if (!err || typeof err !== "object") return null;
  const rec = err as Record<string, unknown>;
  const body = isErrorLike(rec) ? rec : isErrorLike(rec.error) ? rec.error : null;
  if (!body) return null;
  return {
    code: body.code as ErrorCode,
    message: body.message,
    details: (body.details as ErrorBody["details"]) ?? null,
  };
}

function isErrorLike(v: unknown): v is { code: string; message: string; details?: unknown } {
  if (!v || typeof v !== "object") return false;
  const rec = v as Record<string, unknown>;
  return typeof rec.code === "string" && typeof rec.message === "string";
}


const ERROR_KEYS: Record<ErrorCode, Key> = {
  AUTH_FAILED: "error.authFailed",
  PROTOCOL_VERSION_MISMATCH: "error.protocolMismatch",
  SUPERSEDED: "error.superseded",
  INVALID_PARAM: "error.invalidParam",
  NOT_FOUND: "error.notFound",
  CLONE_FAILED: "error.cloneFailed",
  HARNESS_NOT_SIGNED_IN: "error.harnessNotSignedIn",
  HARNESS_UNAVAILABLE: "error.harnessUnavailable",
  FILE_CONFLICT: "error.fileConflict",
  SESSION_EXISTS: "error.sessionExists",
  SEQ_TOO_OLD: "error.seqTooOld",
  INTERNAL: "error.internal",
};

/**
 * ホストのエラーコードから画面に出す文言のキーを選ぶ。未知のコードは汎用キー。
 * ホストの生の `message` は画面本文に出さず、`title` 属性などの補足にだけ使う。
 */
export function errorMessageKey(code: string | null | undefined): Key {
  if (code && Object.prototype.hasOwnProperty.call(ERROR_KEYS, code)) {
    return ERROR_KEYS[code as ErrorCode];
  }
  return "error.unknown";
}

/**
 * エラー表示要素に、コード別の文言を本文、ホストの生メッセージを `title` に設定する。
 */
export function setErrorText(
  el: HTMLElement,
  text: string,
  rawMessage: string | null | undefined,
): void {
  el.textContent = text;
  if (rawMessage) {
    el.title = rawMessage;
  } else {
    el.removeAttribute("title");
  }
}
