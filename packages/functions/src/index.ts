/**
 * @pylonsync/functions — TypeScript function definitions for pylon.
 *
 * This is the developer-facing API. App developers import from here
 * to define queries, mutations, and actions.
 *
 * @example
 * ```typescript
 * import { mutation, v } from "@pylonsync/functions";
 *
 * export default mutation({
 *   args: { lotId: v.string(), amount: v.number() },
 *   async handler(ctx, args) {
 *     const lot = await ctx.db.get("Lot", args.lotId);
 *     // ...
 *   },
 * });
 * ```
 */

export { query, mutation, action } from "./define";
export { v, validateArgs } from "./validators";
export { isWorkflowSignal, workflow } from "./workflows";
export type { RawResponse, RawResponseInit } from "./response";
export {
  agent,
  isAgentDefinition,
  validatorToJsonSchema,
  validatorSchemaToJsonSchema,
} from "./agent";
export type {
  AgentDefinition,
  AgentTool,
  AgentToolRun,
  AgentCallArgs,
  AgentResult,
} from "./agent";
export type {
  WorkflowDefinition,
  WorkflowRun,
  WorkflowRunRequest,
  WorkflowRunnerResponse,
  WorkflowStepResult,
} from "./workflows";
export { resetDb, installTestIsolation } from "./testing";
export { slugifyName, availableSlug } from "./slugify";
// SSR page response controller — pages/layouts receive `response` in
// props (response.setStatus / redirect / notFound / setHeader / setCookie).
// Type-only; the runtime instance is injected per-render by the SSR adapter.
export type {
  SsrResponse,
  SsrCookieOptions,
  SsrMetadata,
  Sitemap,
  SitemapEntry,
  Robots,
  RobotsRule,
} from "./ssr-runtime";
export type {
  QueryCtx,
  MutationCtx,
  ActionCtx,
  DbReader,
  DbWriter,
  Stream,
  Scheduler,
  AuthInfo,
  ProviderToken,
  VerifiedOidcToken,
  AuthMode,
  AuthRequirement,
  FnDefinition,
  Validator,
  AnyValidator,
  ValidatorSchema,
  InferValidator,
  InferArgs,
  RequireMember,
  RequireMemberOptions,
  Shards,
  ShardsReader,
  ShardsWriter,
  ShardInfo,
  ShardTransfer,
  Services,
  ServiceInstance,
  ServiceFetchInit,
  MemberRow,
  Workflows,
  WorkflowRunSummary,
  WorkflowRunStatus,
  Audit,
  AuditLog,
  AuditEntry,
  Agents,
  AgentRunOptions,
  VectorSearchQuery,
  VectorSearchResult,
  SearchResult,
  PaginationResult,
  // LLM + realtime surfaces. A handler writing an agent tool loop
  // builds its own message array and branches on stream events, so
  // these have to be nameable from app code.
  Llm,
  LlmMessage,
  LlmContentBlock,
  LlmCacheControl,
  LlmMediaSource,
  LlmTool,
  LlmToolChoice,
  LlmCompleteRequest,
  LlmCompleteResponse,
  LlmUsage,
  LlmStreamEvent,
  Rooms,
  // Platform domains — app authors name these when handling ctx.domains
  // results (the DNS the end-customer must set).
  Domains,
  TenantDomainResult,
  TenantDomainRecord,
  TenantDomainDns,
  DomainAvailability,
  DomainContact,
  RegisterDomainOptions,
  RegisteredDomainResult,
  // File storage from functions.
  Files,
  ActionFiles,
  Crdt,
  StoreFileOptions,
  StoredFile,
  FileInfo,
  ReadFile,
  OrderDirection,
  OrderSpec,
  QueryFilter,
} from "./types";
