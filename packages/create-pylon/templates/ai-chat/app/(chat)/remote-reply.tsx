"use client";

import { useEffect, useState } from "react";
import { resumeStream } from "@pylonsync/react";
import type { MessageRow } from "@/lib/chat";
import { AssistantMessage } from "@/components/chat/message";

// A reply that another tab (or this tab before a reload) is streaming.
// Attaches to its resumable stream and shows tokens as they arrive; the row
// itself switches to "done" when the reply is stored.
export function RemoteReply({ row, textStore }: { row: MessageRow; textStore: Map<string, string> }) {
  const [text, setText] = useState(row.content);

  useEffect(() => {
    if (!row.streamId) return;
    let cancelled = false;
    let acc = "";
    const gen = resumeStream(row.streamId);
    (async () => {
      try {
        for await (const chunk of gen) {
          if (cancelled) break;
          acc += chunk;
          textStore.set(row.id, acc);
          setText(acc);
        }
      } catch {
        /* the stream expired or the reply finished; the synced row takes over */
      }
    })();
    return () => {
      cancelled = true;
      textStore.delete(row.id);
      void gen.return(undefined);
    };
  }, [row.id, row.streamId, textStore]);

  return <AssistantMessage content={text} status="streaming" model={row.model} canRegenerate={false} />;
}
