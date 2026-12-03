export const FORGET_SOURCES_LIMIT = 1000;
export const SOURCE_ALLOWLIST_LIMIT = 1000;

export interface Scope {
  user?: string;
  project?: string;
}

export interface Head {
  revisionId: string;
  version: string;
}

export interface HealthInfo {
  status: string;
  version?: string;
  [key: string]: unknown;
}

export interface ToolDescriptor {
  name: string;
  method: string;
  path: string;
  description: string;
  readOnly: boolean;
  destructive: boolean;
  inputSchema: Record<string, unknown>;
}

export type MemoryEdit =
  | { command: "str_replace"; old: string; new: string; replace_all?: boolean }
  | { command: "insert"; line: number; text: string };

export interface MemoryContextRequest {
  scope?: Scope;
  budget_tokens?: number;
  query?: string;
  referenced_paths?: readonly string[];
  include_knowledge?: boolean;
  include_personal?: boolean;
}

export interface MemoryContext {
  text: string;
  tokens: number;
  scope: string;
  notes: string[];
  [key: string]: unknown;
}

export interface MemoryListRequest {
  scope?: Scope;
  category?: string;
  include_trashed?: boolean;
  after?: string;
  limit?: number;
}

export interface ListedFile {
  memoryId: string;
  path: string;
  revisionId: string;
  version: string;
  trashed: boolean;
  category?: string | null;
  displayName?: string;
  description?: string;
  sizeBytes?: number;
  updatedAt?: string;
}

export interface MemoryList {
  scope?: string;
  treeRevision?: number;
  total?: number;
  nextAfter?: string | null;
  tree?: string;
  files: ListedFile[];
}

export interface MemoryReadRequest {
  scope?: Scope;
  path?: string;
  memory_id?: string;
  revision_id?: string;
  include_entries?: boolean;
}

export interface MemoryEntry {
  entryId: string;
  text: string;
}

export interface MemoryFile {
  scope?: string;
  memoryId: string;
  path: string;
  category?: string | null;
  description?: string;
  displayName?: string;
  revisionId: string;
  version: string;
  isHead: boolean;
  head: Head;
  updatedAt?: string;
  text: string;
  entries?: MemoryEntry[];
  [key: string]: unknown;
}

export interface MemoryWriteRequest {
  scope?: Scope;
  path: string;
  text?: string;
  edit?: MemoryEdit;
  description?: string;
  expected_revision_id?: string;
  merge?: boolean;
  idempotency_key?: string;
}

export interface WriteOutcome {
  memoryId: string;
  head: Head;
  seq: number;
  changed: boolean;
  replayed: boolean;
  revisionId: string;
  treeRevision?: number;
  scope?: string;
  path?: string;
  created?: boolean;
  [key: string]: unknown;
}

export interface MemoryUpdateMetadataRequest {
  scope?: Scope;
  path?: string;
  memory_id?: string;
  expected_revision_id: string;
  description?: string;
  display_name?: string;
}

export interface MetadataOutcome extends WriteOutcome {
  path: string;
  displayName: string;
  description: string;
}

export interface MemoryHistoryRequest {
  scope?: Scope;
  path?: string;
  memory_id?: string;
}

export interface MemoryRevision {
  revisionId: string;
  seq: number;
  change: string;
  createdAt: string;
  version: string;
  path: string;
  isHead: boolean;
}

export interface MemoryHistory {
  scope?: string;
  memoryId: string;
  revisions: MemoryRevision[];
}

export interface MemoryUndoRequest {
  scope?: Scope;
  path?: string;
  memory_id?: string;
  expected_revision_id: string;
  target_revision_id?: string;
}

export interface MemoryDeleteRequest {
  scope?: Scope;
  path?: string;
  memory_id?: string;
  expected_revision_id: string;
}

export interface MemoryRestoreRequest {
  scope?: Scope;
  path?: string;
  memory_id?: string;
}

export interface MemoryForgetRequest {
  scope?: Scope;
  path?: string;
  memory_id?: string;
  entry_id?: string;
  text?: string;
}

export interface ForgetReceipt {
  erasureSeq: number;
  filesAffected: string[];
  filesPurged: string[];
  revisionsPurged: number;
  generation?: number;
  receiptsRetired?: number;
  recovery?: string;
}

export interface MemoryForgetResult {
  scope?: string;
  receipt: ForgetReceipt;
}

export interface MemoryExportRequest {
  scope?: Scope;
  instruction_files?: "refuse" | "skip" | "allow_marked";
}

export interface ExportedFile {
  memoryId: string;
  path: string;
  revisionId: string;
  version: string;
  sha256: string;
  text: string;
  [key: string]: unknown;
}

export interface MemoryExport {
  scope: string;
  files: ExportedFile[];
  [key: string]: unknown;
}

export interface Episode {
  id?: string;
  speaker?: string;
  occurred_at?: string;
  text: string;
}

export interface KnowledgeIngestRequest {
  scope?: Scope;
  source_id?: string;
  title?: string;
  collection?: string;
  kind?: "document" | "conversation" | (string & {});
  text?: string;
  occurred_at?: string;
  episodes?: readonly Episode[];
  metadata?: Readonly<Record<string, string>>;
  replace?: boolean;
}

export interface IngestReport {
  episodes_added: number;
  episodes_unchanged: number;
  replaced?: boolean;
  chunks_added?: number;
}

export interface KnowledgeIngestResult {
  scope?: string;
  sourceId: string;
  partition?: string;
  collection?: string;
  captured?: boolean;
  replaced: boolean;
  autoCurated?: number;
  report: IngestReport;
  jobs?: unknown;
  enrichment?: unknown;
}

export interface KnowledgeSearchRequest {
  scope?: Scope;
  query: string;
  limit?: number;
  budget_tokens?: number;
  as_of?: string;
  valid_at?: string;
  source_ids?: readonly string[];
  collections?: readonly string[];
}

export interface ItemRef {
  kind?: string;
  id: string;
}

export interface Citation {
  reference?: string;
  source_id: string;
  source_title?: string | null;
  episode_id?: string | null;
  speaker?: string | null;
  occurred_at?: string | null;
  char_start?: number | null;
  char_end?: number | null;
  quote: string;
  source_metadata?: Record<string, string> | null;
}

export interface SearchHit {
  item: ItemRef;
  rank?: number;
  score: number;
  text: string;
  tokens?: number;
  source_id?: string | null;
  occurred_at?: string | null;
  fact?: unknown;
  citation?: Citation | null;
}

export interface Allowance {
  limit: number;
  used: number;
}

export interface KnowledgeSearchResult {
  scope?: string;
  hits: SearchHit[];
  used_tokens?: number;
  omitted?: number;
  degraded?: string[];
  method?: string;
  allowance?: Allowance | null;
}

export interface KnowledgeFetchRequest {
  scope?: Scope;
  id: string;
  budget_tokens?: number;
  as_of?: string;
  valid_at?: string;
  source_ids?: readonly string[];
  collections?: readonly string[];
}

export interface KnowledgeCiteRequest {
  scope?: Scope;
  id: string;
  source_ids?: readonly string[];
  collections?: readonly string[];
}

export interface KnowledgeCitations {
  scope: string;
  id: string;
  citations: Citation[];
}

export interface KnowledgeIndexRequest {
  scope?: Scope;
  level?: number;
  collection?: string;
  prefix?: string;
  cursor?: number;
  budget_tokens?: number;
  source_ids?: readonly string[];
  collections?: readonly string[];
}

export interface KnowledgeTraverseRequest {
  scope?: Scope;
  start: string;
  depth?: number;
  fanout?: number;
  as_of?: string;
  valid_at?: string;
  source_ids?: readonly string[];
  collections?: readonly string[];
}

export interface KnowledgeStatusRequest {
  scope?: Scope;
}

export interface KnowledgeStatus {
  scope: string;
  enrichment: unknown;
}

export interface KnowledgeSummarizeRequest {
  scope?: Scope;
  source_id?: string;
  text?: string;
  episodes?: readonly Episode[];
  source_ids?: readonly string[];
  collections?: readonly string[];
}

export interface TokenUsage {
  inputTokens: number;
  outputTokens: number;
}

export interface KnowledgeSummary {
  scope: string;
  summary: string;
  model: string;
  usage: TokenUsage;
}

export interface KnowledgeForgetSourceRequest {
  scope?: Scope;
  source_id: string;
}

export interface ForgetSourceReceipt {
  episodes: number;
  chunks: number;
  facts_deleted?: number;
}

export interface KnowledgeForgetSourceResult {
  scope?: string;
  sourceId?: string;
  receipt: ForgetSourceReceipt;
}

export interface KnowledgeForgetSourcesRequest {
  scope?: Scope;
  source_ids: readonly string[];
}

export interface ForgottenSource {
  sourceId: string;
  receipt: ForgetSourceReceipt;
}

export interface KnowledgeForgetSourcesResult {
  scope?: string;
  forgotten: ForgottenSource[];
  missing: string[];
}

export interface KnowledgeRebuildProjectionRequest {
  scope?: Scope;
}

export interface KnowledgeRebuildResult {
  scope: string;
  queued: number;
  jobs?: unknown;
}
