"use client";

import type { ReactNode } from "react";
import { isStaleStream, type MessageRow } from "@/lib/chat";
import { AssistantMessage, UserMessage } from "./message";

export interface ThreadProps {
  messages: MessageRow[];
  now: number;
  // This tab's reply in progress, when it streams in this conversation.
  local: { text: string; userText: string | null; knownIds: Set<string> } | null;
  busy: boolean;
  isExample: boolean;
  providerConfigured?: boolean;
  onRegenerate: () => void;
  // A reply another tab is streaming. The container follows its stream.
  renderRemote: (row: MessageRow) => ReactNode;
}

/**
 * The messages in one conversation. Until this tab's new rows sync in, the
 * sent text and the streaming reply show from `local`.
 */
export function Thread({ messages, now, local, busy, isExample, providerConfigured, onRegenerate, renderRemote }: ThreadProps) {
  const lastAssistant = [...messages].reverse().find((m) => m.role === "assistant");
  const newUserRowSynced =
    local?.userText != null && messages.some((m) => m.role === "user" && !local.knownIds.has(m.id));
  const newAssistantRowSynced = local != null && messages.some((m) => m.role === "assistant" && !local.knownIds.has(m.id));

  return (
    <div className="mx-auto w-full max-w-[46rem] px-4 pb-10 pt-4 sm:px-6 sm:pt-8">
      <div className="space-y-9">
        {messages.map((m) => {
          if (m.role === "user") return <UserMessage key={m.id} content={m.content} />;
          const isLast = m.id === lastAssistant?.id;
          const canRegenerate = isLast && !busy && !isExample;
          if (m.status === "streaming") {
            if (isStaleStream(m, now)) {
              return (
                <AssistantMessage
                  key={m.id}
                  content={m.content}
                  status="interrupted"
                  model={m.model}
                  canRegenerate={canRegenerate}
                  onRegenerate={onRegenerate}
                />
              );
            }
            if (local) {
              return (
                <AssistantMessage key={m.id} content={local.text} status="streaming" model={m.model} canRegenerate={false} />
              );
            }
            return <div key={m.id}>{renderRemote(m)}</div>;
          }
          return (
            <AssistantMessage
              key={m.id}
              content={m.content}
              status={m.status ?? "done"}
              errorCode={m.errorCode}
              model={m.model}
              canRegenerate={canRegenerate}
              onRegenerate={onRegenerate}
              providerConfigured={providerConfigured}
            />
          );
        })}
        {local && local.userText != null && !newUserRowSynced ? <UserMessage content={local.userText} pending /> : null}
        {local && !newAssistantRowSynced ? (
          <AssistantMessage content={local.text} status="streaming" canRegenerate={false} />
        ) : null}
      </div>
    </div>
  );
}
