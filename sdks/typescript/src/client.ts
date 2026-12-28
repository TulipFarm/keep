import { KeepError, parseErrorCode } from "./errors.ts";
import type {
  HealthInfo,
  KnowledgeCitations,
  KnowledgeCiteRequest,
  KnowledgeContext,
  KnowledgeContextRequest,
  KnowledgeFetchRequest,
  KnowledgeForgetSourceRequest,
  KnowledgeForgetSourceResult,
  KnowledgeForgetSourcesRequest,
  KnowledgeForgetSourcesResult,
  KnowledgeIndexRequest,
  KnowledgeIngestBatchRequest,
  KnowledgeIngestBatchResult,
  KnowledgeIngestRequest,
  KnowledgeIngestResult,
  KnowledgeOperation,
  KnowledgeOperationRequest,
  KnowledgeRebuildProjectionRequest,
  KnowledgeRebuildResult,
  KnowledgeSearchRequest,
  KnowledgeSearchResult,
  KnowledgeStatus,
  KnowledgeStatusRequest,
  KnowledgeSummarizeRequest,
  KnowledgeSummary,
  KnowledgeTraverseRequest,
  MemoryContext,
  MemoryContextRequest,
  MemoryDeleteRequest,
  MemoryEntryAddRequest,
  MemoryEntryAddResult,
  MemoryEntryList,
  MemoryEntryListRequest,
  MemoryEntryRemoveRequest,
  MemoryEntryRemoveResult,
  MemoryEntryUpdateRequest,
  MemoryEntryUpdateResult,
  MemoryExport,
  MemoryExportRequest,
  MemoryFile,
  MemoryForgetRequest,
  MemoryForgetResult,
  MemoryHistory,
  MemoryHistoryRequest,
  MemoryList,
  MemoryListRequest,
  MemoryReadRequest,
  MemoryRestoreRequest,
  MemoryUndoRequest,
  MemoryUpdateMetadataRequest,
  MemoryWriteRequest,
  MetadataOutcome,
  Scope,
  ScopeDeleteRequest,
  ScopeDeleteResult,
  ToolDescriptor,
  WriteOutcome,
} from "./types.ts";

export interface KeepClientOptions {
  endpoint: string | URL;
  token?: string;
  timeoutMs?: number;
  defaultScope?: Scope;
  fetch?: typeof globalThis.fetch;
}

function validateOrigin(raw: string | URL): string {
  const input = typeof raw === "string" ? raw.trim() : raw.href;
  let url: URL;
  try {
    url = new URL(input);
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

function isTimeoutError(err: unknown): boolean {
  return (
    err instanceof Error &&
    (err.name === "TimeoutError" || err.name === "AbortError")
  );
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
    return this.getJson<HealthInfo>("/v1/health", false);
  }

  live(): Promise<HealthInfo> {
    return this.getJson<HealthInfo>("/v1/health/live", false);
  }

  ready(): Promise<HealthInfo> {
    return this.getJson<HealthInfo>("/v1/health/ready", false);
  }

  async tools(): Promise<ToolDescriptor[]> {
    const res = await this.getJson<{ tools: ToolDescriptor[] }>("/v1/tools", true);
    return res.tools;
  }

  deleteScope(req: ScopeDeleteRequest): Promise<ScopeDeleteResult> {
    return this.postJson("/v1/scope/delete", { ...req });
  }

  private headers(hasBody: boolean, withAuth: boolean): Record<string, string> {
    const headers: Record<string, string> = { accept: "application/json" };
    if (hasBody) {
      headers["content-type"] = "application/json";
    }
    if (withAuth && this.token) {
      headers["authorization"] = `Bearer ${this.token}`;
    }
    return headers;
  }

  async getJson<T>(path: string, withAuth = true): Promise<T> {
    return this.request<T>("GET", path, undefined, withAuth);
  }

  async postJson<T>(path: string, body: Record<string, unknown>): Promise<T> {
    const payload =
      body.scope === undefined && this.defaultScope !== undefined
        ? { ...body, scope: this.defaultScope }
        : body;
    return this.request<T>("POST", path, payload, true);
  }

  private async request<T>(
    method: "GET" | "POST",
    path: string,
    body: Record<string, unknown> | undefined,
    withAuth: boolean,
  ): Promise<T> {
    let response: Response;
    let text: string;
    try {
      response = await this.fetchImpl(`${this.endpoint}${path}`, {
        method,
        headers: this.headers(body !== undefined, withAuth),
        body: body !== undefined ? JSON.stringify(body) : undefined,
        redirect: "error",
        signal: AbortSignal.timeout(this.timeoutMs),
      });
      text = await response.text();
    } catch (err) {
      throw KeepError.unavailable(
        isTimeoutError(err) ? "timeout" : "unreachable",
        err instanceof Error ? err.message : String(err),
        undefined,
        err,
      );
    }

    let parsed: unknown;
    try {
      parsed = text.length > 0 ? JSON.parse(text) : {};
    } catch {
      if (response.status === 503) {
        throw KeepError.unavailable(
          "not_ready",
          `service unavailable (${response.status})`,
          response.status,
        );
      }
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

  updateMetadata(req: MemoryUpdateMetadataRequest): Promise<MetadataOutcome> {
    return this.client.postJson("/v1/memory/update_metadata", { ...req });
  }

  history(req: MemoryHistoryRequest): Promise<MemoryHistory> {
    return this.client.postJson("/v1/memory/history", { ...req });
  }

  undo(req: MemoryUndoRequest): Promise<WriteOutcome> {
    return this.client.postJson("/v1/memory/undo", { ...req });
  }

  delete(req: MemoryDeleteRequest): Promise<WriteOutcome> {
    return this.client.postJson("/v1/memory/delete", { ...req });
  }

  restore(req: MemoryRestoreRequest): Promise<WriteOutcome> {
    return this.client.postJson("/v1/memory/restore", { ...req });
  }

  forget(req: MemoryForgetRequest): Promise<MemoryForgetResult> {
    return this.client.postJson("/v1/memory/forget", { ...req });
  }

  addEntry(req: MemoryEntryAddRequest): Promise<MemoryEntryAddResult> {
    return this.client.postJson("/v1/memory/entry_add", { ...req });
  }

  listEntries(req: MemoryEntryListRequest): Promise<MemoryEntryList> {
    return this.client.postJson("/v1/memory/entry_list", { ...req });
  }

  updateEntry(req: MemoryEntryUpdateRequest): Promise<MemoryEntryUpdateResult> {
    return this.client.postJson("/v1/memory/entry_update", { ...req });
  }

  removeEntries(req: MemoryEntryRemoveRequest): Promise<MemoryEntryRemoveResult> {
    return this.client.postJson("/v1/memory/entry_remove", { ...req });
  }

  export(req: MemoryExportRequest = {}): Promise<MemoryExport> {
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

  ingestBatch(req: KnowledgeIngestBatchRequest): Promise<KnowledgeIngestBatchResult> {
    return this.client.postJson("/v1/knowledge/ingest_batch", { ...req });
  }

  operation(req: KnowledgeOperationRequest): Promise<KnowledgeOperation> {
    return this.client.postJson("/v1/knowledge/operation", { ...req });
  }

  context(req: KnowledgeContextRequest): Promise<KnowledgeContext> {
    return this.client.postJson("/v1/knowledge/context", { ...req });
  }

  search(req: KnowledgeSearchRequest): Promise<KnowledgeSearchResult> {
    return this.client.postJson("/v1/knowledge/search", { ...req });
  }

  fetch(req: KnowledgeFetchRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/fetch", { ...req });
  }

  cite(req: KnowledgeCiteRequest): Promise<KnowledgeCitations> {
    return this.client.postJson("/v1/knowledge/cite", { ...req });
  }

  index(req: KnowledgeIndexRequest = {}): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/index", { ...req });
  }

  traverse(req: KnowledgeTraverseRequest): Promise<Record<string, unknown>> {
    return this.client.postJson("/v1/knowledge/traverse", { ...req });
  }

  status(req: KnowledgeStatusRequest = {}): Promise<KnowledgeStatus> {
    return this.client.postJson("/v1/knowledge/status", { ...req });
  }

  summarize(req: KnowledgeSummarizeRequest): Promise<KnowledgeSummary> {
    return this.client.postJson("/v1/knowledge/summarize", { ...req });
  }

  forgetSource(
    req: KnowledgeForgetSourceRequest,
  ): Promise<KnowledgeForgetSourceResult> {
    return this.client.postJson("/v1/knowledge/forget_source", { ...req });
  }

  forgetSources(
    req: KnowledgeForgetSourcesRequest,
  ): Promise<KnowledgeForgetSourcesResult> {
    return this.client.postJson("/v1/knowledge/forget_sources", { ...req });
  }

  rebuildProjection(
    req: KnowledgeRebuildProjectionRequest = {},
  ): Promise<KnowledgeRebuildResult> {
    return this.client.postJson("/v1/knowledge/rebuild_projection", { ...req });
  }
}
