import type { Head } from "./types.ts";

export const ERROR_CODES = [
  "invalid",
  "unauthorized",
  "permission_denied",
  "not_found",
  "conflict",
  "payload_too_large",
  "limit_exceeded",
  "budget_exceeded",
  "unavailable",
  "internal",
] as const;

export type KnownErrorCode = (typeof ERROR_CODES)[number];

export type ErrorCode = KnownErrorCode | "unknown";

export type UnavailableReason =
  | "timeout"
  | "unreachable"
  | "not_ready"
  | "invalid_response";

export interface KeepApiErrorOptions {
  status: number;
  code: ErrorCode;
  message: string;
  reason?: string;
  details?: unknown;
}

export class KeepError extends Error {
  readonly status?: number;
  readonly code?: ErrorCode;
  readonly reason?: string;
  readonly details?: unknown;
  readonly unavailableReason?: UnavailableReason;

  constructor(
    message: string,
    opts?: {
      status?: number;
      code?: ErrorCode;
      reason?: string;
      details?: unknown;
      unavailableReason?: UnavailableReason;
      cause?: unknown;
    },
  ) {
    super(message, { cause: opts?.cause });
    this.name = "KeepError";
    this.status = opts?.status;
    this.code = opts?.code;
    this.reason = opts?.reason;
    this.details = opts?.details;
    this.unavailableReason = opts?.unavailableReason;
  }

  get isNotFound(): boolean {
    return this.code === "not_found";
  }

  get isConflict(): boolean {
    return this.code === "conflict";
  }

  get isRetryable(): boolean {
    return this.code === "unavailable" || this.unavailableReason !== undefined;
  }

  conflictHead(): Head | undefined {
    if (this.code !== "conflict" || typeof this.details !== "object" || this.details === null) {
      return undefined;
    }
    const current = (this.details as { current?: unknown }).current;
    if (typeof current !== "object" || current === null) {
      return undefined;
    }
    const { revisionId, version } = current as { revisionId?: unknown; version?: unknown };
    if (typeof revisionId === "string" && typeof version === "string") {
      return { revisionId, version };
    }
    return undefined;
  }

  static api(opts: KeepApiErrorOptions): KeepError {
    return new KeepError(`keep api error (${opts.code}): ${opts.message}`, {
      status: opts.status,
      code: opts.code,
      reason: opts.reason,
      details: opts.details,
    });
  }

  static unavailable(
    reason: UnavailableReason,
    message: string,
    status?: number,
    cause?: unknown,
  ): KeepError {
    return new KeepError(`keep unavailable (${reason}): ${message}`, {
      status,
      unavailableReason: reason,
      cause,
    });
  }
}

const KNOWN_CODES: ReadonlySet<string> = new Set<string>(ERROR_CODES);

export function parseErrorCode(raw: unknown): ErrorCode {
  if (typeof raw === "string" && KNOWN_CODES.has(raw)) {
    return raw as ErrorCode;
  }
  return "unknown";
}
