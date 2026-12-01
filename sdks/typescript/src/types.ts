export interface Scope {
  user?: string;
  project?: string;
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
  referenced_paths?: string[];
  include_knowledge?: boolean;
  include_personal?: boolean;
}

export interface MemoryContext {
  text: string;
  tokens: number;
  scope: string;
  notes?: string[];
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
  trashed?: boolean;
  category?: string;
  displayName?: string;
  description?: string;
  sizeBytes?: number;
  updatedAt?: string;
}

export interface MemoryList {
  scope: string;
  treeRevision?: number;
  total?: number;
  nextAfter?: string;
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

export interface MemoryFile {
  scope: string;
  memoryId: string;
  path: string;
  revisionId: string;
  version: string;
  text: string;
  description?: string;
  displayName?: string;
  entries?: Array<{ entryId: string; text: string }>;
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
  scope: string;
  path: string;
  created: boolean;
  revisionId: string;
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

export interface MemoryHistoryRequest {
  scope?: Scope;
  path?: string;
  memory_id?: string;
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

export interface MemoryExportRequest {
  scope?: Scope;
  instruction_files?: "refuse" | "skip" | "allow_marked";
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
  kind?: "document" | "conversation";
  text?: string;
  occurred_at?: string;
  episodes?: Episode[];
  metadata?: Record<string, string>;
  replace?: boolean;
}

export interface KnowledgeIngestResult {
  scope: string;
  sourceId: string;
  partition: string;
  collection: string;
  captured: boolean;
  replaced: boolean;
  autoCurated?: number;
  report: {
    episodes_added: number;
    episodes_unchanged: number;
    replaced: boolean;
  };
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
  source_ids?: string[];
  collections?: string[];
}

export interface KnowledgeFetchRequest {
  scope?: Scope;
  id: string;
  budget_tokens?: number;
  as_of?: string;
  valid_at?: string;
  source_ids?: string[];
  collections?: string[];
}

export interface KnowledgeCiteRequest {
  scope?: Scope;
  id: string;
  source_ids?: string[];
  collections?: string[];
}

export interface KnowledgeIndexRequest {
  scope?: Scope;
  level?: number;
  collection?: string;
  prefix?: string;
  cursor?: number;
  budget_tokens?: number;
  source_ids?: string[];
  collections?: string[];
}

export interface KnowledgeTraverseRequest {
  scope?: Scope;
  start: string;
  depth?: number;
  fanout?: number;
  as_of?: string;
  valid_at?: string;
  source_ids?: string[];
  collections?: string[];
}

export interface KnowledgeStatusRequest {
  scope?: Scope;
}

export interface KnowledgeSummarizeRequest {
  scope?: Scope;
  source_id?: string;
  text?: string;
  episodes?: Episode[];
  source_ids?: string[];
  collections?: string[];
}

export interface KnowledgeForgetSourceRequest {
  scope?: Scope;
  source_id: string;
}

export interface KnowledgeForgetSourcesRequest {
  scope?: Scope;
  source_ids: string[];
}

export interface KnowledgeRebuildProjectionRequest {
  scope?: Scope;
}
