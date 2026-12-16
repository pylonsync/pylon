// The tool calls the assistant made in one conversation, for the details
// panel. Pure: reads the synced AgentRun and AgentMessage rows.

import { describeToolCall, toolRefusal } from "./format";

export interface AgentRunRow {
  id: string;
  status: string;
  steps?: number | null;
  error?: string | null;
  updatedAt: string;
  context?: { conversationId?: string } | null;
}

export interface AgentMessageRow {
  id: string;
  runId: string;
  role: string;
  content: unknown;
  createdAt: string;
}

export interface ActivityEntry {
  id: string;
  label: string;
  at: string;
}

/** True when the run belongs to the conversation. */
export function runBelongsTo(run: AgentRunRow, conversation: { id: string; agentRunId?: string | null }): boolean {
  return run.id === conversation.agentRunId || run.context?.conversationId === conversation.id;
}

/**
 * The newest `limit` tool calls in the conversation's runs, newest first. A
 * call the tool refused reads "Refused: …" with the reason.
 */
export function conversationActivity(
  conversation: { id: string; agentRunId?: string | null },
  runs: AgentRunRow[],
  agentMessages: AgentMessageRow[],
  limit = 8,
): ActivityEntry[] {
  const runIds = new Set(runs.filter((r) => runBelongsTo(r, conversation)).map((r) => r.id));
  const refusals = new Map<string, string | null>();
  for (const m of agentMessages) {
    if (!runIds.has(m.runId) || m.role !== "user" || !Array.isArray(m.content)) continue;
    for (const block of m.content as { type?: string; tool_use_id?: string; content?: unknown; is_error?: boolean }[]) {
      if (block.type === "tool_result" && block.tool_use_id) {
        refusals.set(block.tool_use_id, toolRefusal(block.content, block.is_error === true));
      }
    }
  }
  const activity: ActivityEntry[] = [];
  for (const m of agentMessages) {
    if (!runIds.has(m.runId) || m.role !== "assistant" || !Array.isArray(m.content)) continue;
    for (const block of m.content as { type?: string; id?: string; name?: string; input?: Record<string, unknown> }[]) {
      if (block.type === "tool_use" && block.name) {
        const refused = block.id ? refusals.get(block.id) : null;
        const label = describeToolCall(block.name, block.input ?? {});
        activity.push({
          id: block.id ?? `${m.id}-${activity.length}`,
          label: refused ? `Refused: ${label.charAt(0).toLowerCase()}${label.slice(1)}. ${refused}` : label,
          at: m.createdAt,
        });
      }
    }
  }
  return activity.sort((a, b) => (a.at < b.at ? 1 : -1)).slice(0, limit);
}
