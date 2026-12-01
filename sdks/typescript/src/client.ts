import { KeepError, parseErrorCode } from "./errors.ts";
import type {
  HealthInfo,
  KnowledgeCiteRequest,
  KnowledgeFetchRequest,
  KnowledgeForgetSourceRequest,
  KnowledgeForgetSourcesRequest,
  KnowledgeIndexRequest,
  KnowledgeIngestRequest,
  KnowledgeIngestResult,
  KnowledgeRebuildProjectionRequest,
  KnowledgeSearchRequest,
  KnowledgeStatusRequest,
  KnowledgeSummarizeRequest,
  KnowledgeTraverseRequest,
  MemoryContext,
  MemoryContextRequest,
  MemoryDeleteRequest,
  MemoryExportRequest,
  MemoryFile,
  MemoryForgetRequest,
  MemoryHistoryRequest,
  MemoryList,
  MemoryListRequest,
  MemoryReadRequest,
  MemoryRestoreRequest,
  MemoryUndoRequest,
  MemoryUpdateMetadataRequest,
  MemoryWriteRequest,
  Scope,
  ToolDescriptor,
  WriteOutcome,
} from "./types.ts";

export interface KeepClientOptions {
  endpoint: string;
  token?: string;
  timeoutMs?: number;
  defaultScope?: Scope;
  fetch?: typeof globalThis.fetch;
}

function validateOrigin(raw: string): string {
  let url: URL;
  try {
    url = new URL(raw.trim());
  } catch {
    throw new Error("endpoint must be a valid HTTP(S) origin");
  }
  if (
    (url.protocol !== "http:" && url.protocol !== "https:") ||
    url.username !== "" ||
    url.password !== "" ||
    url.search !== "" ||
    url.hash !== "" ||
    url.pathname !== "/"
  ) {
    throw new Error(
      "endpoint must be an HTTP(S) origin without credentials, query, fragment, or path",
    );
  }
  return url.origin;
}

export class KeepClient {
  readonly endpoint: string;
  private readonly token?: string;
  private readonly timeoutMs: number;
  private readonly defaultScope?: Scope;
  private readonly fetchImpl: typeof globalThis.fetch;

  readonly memory: MemoryClient;
  readonly knowledge: KnowledgeClient;

  constructor(options: KeepClientOptions) {
    this.endpoint = validateOrigin(options.endpoint);
    this.token = options.token?.trim() || undefined;
    this.timeoutMs = options.timeoutMs ?? 60_000;
    this.defaultScope = options.defaultScope;
    this.fetchImpl = options.fetch ?? globalThis.fetch;
    this.memory = new MemoryClient(this);
    this.knowledge = new KnowledgeClient(this);
  }

  forScope(scope: Scope): KeepClient {
    return new KeepClient({
      endpoint: this.endpoint,
      token: this.token,
      timeoutMs: this.timeoutMs,
      defaultScope: scope,
      fetch: this.fetchImpl,
    });
  }

  health(): Promise<HealthInfo> {
    return this.getJson<HealthInfo>("/v1/health");
  }

  live(): Promise<HealthInfo> {
    return this.getJson<HealthInfo>("/v1/health/live");
  }

  ready(): Promise<HealthInfo> {
    return this.getJson<HealthInfo>("/v1/health/ready");
  }

  async tools(): Promise<ToolDescriptor[]> {
    const res = await this.getJson<{ tools: ToolDescriptor[] }>("/v1/tools");
    return res.tools;
  }

  private headers(hasBody: boolean): Record<string, string> {
    const headers: Record<string, string> = { accept: "application/json" };
    if (hasBody) {
      headers["content-type"] = "application/json";
    }
    if (this.token) {
      headers["authorization"] = `Bearer ${this.token}`;
    }
    return headers;
  }

  async getJson<T>(path: string): Promise<T> {
    return this.request<T>("GET", path);
  }

  async postJson<T>(path: string, body: Record<string, unknown>): Promise<T> {
    const payload =
      body.scope === undefined && this.defaultScope !== undefined
        ? { ...body, scope: this.defaultScope }
        : body;
    return this.request<T>("POST", path, payload);
  }

  private async request<T>(
    method: "GET" | "POST",
    path: string,
    body?: Record<string, unknown>,
  ): Promise<T> {
    let response: Response;
    try {
      response = await this.fetchImpl(`${this.endpoint}${path}`, {
        method,
        headers: this.headers(body !== undefined),
        body: body !== undefined ? JSON.stringify(body) : undefined,
        signal: AbortSignal.timeout(this.timeoutMs),
      });
    } catch (err) {
      const isTimeout =
        err instanceof DOMException &&
        (err.name === "TimeoutError" || err.name === "AbortError");
      throw KeepError.unavailable(
        isTimeout ? "timeout" : "unreachable",
        err instanceof Error ? err.message : String(err),
        undefined,
        err,
      );
    }

    const text = await response.text();
    let parsed: unknown;
    try {
      parsed = text.length > 0 ? JSON.parse(text) : {};
    } catch {
      throw KeepError.unavailable(
        "invalid_response",
        `non-JSON response (${response.status})`,
        response.status,
      );
    }

    if (!response.ok) {
      const errObj =
        typeof parsed === "object" &&
        parsed !== null &&
        "error" in parsed &&
        typeof (parsed as { error: unknown }).error === "object" &&
        (parsed as { error: unknown }).error !== null
          ? ((parsed as { error: Record<string, unknown> }).error)
          : undefined;
      if (errObj) {
        throw KeepError.api({
          status: response.status,
          code: parseErrorCode(errObj.code),
          message:
            typeof errObj.message === "string"
              ? errObj.message
              : `HTTP ${response.status}`,
          reason: typeof errObj.reason === "string" ? errObj.reason : undefined,
          details: errObj.details,
        });
      }
      if (response.status === 503) {
        throw KeepError.unavailable(
          "not_ready",
          `service unavailable (${response.status})`,
          response.status,
        );
      }
      throw KeepError.api({
        status: response.status,
        code: "unknown",
        message: `HTTP ${response.status}`,
        details: parsed,
      });
    }

    return parsed as T;
  }
}

export class MemoryClient {
  private readonly client: KeepClient;

  constructor(client: KeepClient) {
    this.client = client;
  }

  context(req: MemoryContextRequest = {}): Promise<MemoryContext> {
    return this.client.postJson("/v1/memory/context", { ...req });
  }

  list(req: MemoryListRequest = {}): Promise<MemoryList> {
    return this.client.postJson("/v1/memory/list", { ...req });
  }

  read(req: MemoryReadRequest): Promise<MemoryFile> {
    return this.client.postJson("/v1/memory/read", { ...req });
  }

  write(req: MemoryWriteRequest): Promise<WriteOutcome> {
    return this.client.postJson("/v1/memory/write", { ...req });
  }

  updateMetadata(
    req: MemoryUpdateMetadataRequest,
  ): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/memory/update_metadata", { ...req });
  }

  history(req: MemoryHistoryRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/memory/history", { ...req });
  }

  undo(req: MemoryUndoRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/memory/undo", { ...req });
  }

  delete(req: MemoryDeleteRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/memory/delete", { ...req });
  }

  restore(req: MemoryRestoreRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/memory/restore", { ...req });
  }

  forget(req: MemoryForgetRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/memory/forget", { ...req });
  }

  export(req: MemoryExportRequest = {}): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/memory/export", { ...req });
  }
}

export class KnowledgeClient {
  private readonly client: KeepClient;

  constructor(client: KeepClient) {
    this.client = client;
  }

  ingest(req: KnowledgeIngestRequest): Promise<KnowledgeIngestResult> {
    return this.client.postJson("/v1/knowledge/ingest", { ...req });
  }

  search(req: KnowledgeSearchRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/search", { ...req });
  }

  fetch(req: KnowledgeFetchRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/fetch", { ...req });
  }

  cite(req: KnowledgeCiteRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/cite", { ...req });
  }

  index(req: KnowledgeIndexRequest = {}): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/index", { ...req });
  }

  traverse(req: KnowledgeTraverseRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/traverse", { ...req });
  }

  status(req: KnowledgeStatusRequest = {}): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/status", { ...req });
  }

  summarize(req: KnowledgeSummarizeRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/summarize", { ...req });
  }

  forgetSource(
    req: KnowledgeForgetSourceRequest,
  ): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/forget_source", { ...req });
  }

  forgetSources(
    req: KnowledgeForgetSourcesRequest,
  ): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/forget_sources", { ...req });
  }

  rebuildProjection(
    req: KnowledgeRebuildProjectionRequest = {},
  ): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/rebuild_projection", { ...req });
  }
}
