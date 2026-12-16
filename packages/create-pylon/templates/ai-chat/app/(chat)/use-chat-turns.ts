"use client";

import { useCallback, useRef, useState } from "react";
import { callFn, streamFn } from "@pylonsync/react";
import { siteConfig } from "@/lib/site.config";
import { describeError, type MessageRow } from "@/lib/chat";
import { reportFailure } from "@/lib/report-failure";

// The reply this tab is streaming. `knownIds` holds the message ids that
// existed when it started, so the new rows can be told apart as they sync in.
export interface LocalTurn {
  conversationId: string;
  userText: string | null;
  text: string;
  knownIds: Set<string>;
  stopped: boolean;
}

interface Options {
  currentId: string | null;
  messages: MessageRow[];
  model: string;
  openConversation: (id: string | null, mode?: "push" | "replace") => void;
  setInput: (update: (current: string) => string) => void;
}

/**
 * Sending, regenerating, and stopping replies. `streamFn("respond")` streams
 * this tab's reply; `local` is the copy of it for rendering. `remoteText`
 * holds the text of replies followed from another tab, for Stop.
 */
export function useChatTurns({ currentId, messages, model, openConversation, setInput }: Options) {
  const [local, setLocal] = useState<LocalTurn | null>(null);
  // `turnRef` holds the live turn object the stream loop writes into.
  const turnRef = useRef<LocalTurn | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const remoteText = useRef(new Map<string, string>());
  // Guards the gap between pressing Enter and the turn starting, so a double
  // submit cannot create two conversations. Once the turn starts, `turnRef`
  // takes over.
  const sendingRef = useRef(false);

  const startLocal = useCallback((turn: LocalTurn) => {
    turnRef.current = turn;
    setLocal({ ...turn });
  }, []);
  const renderLocal = useCallback((turn: LocalTurn) => {
    if (turnRef.current === turn) setLocal({ ...turn });
  }, []);
  const endLocal = useCallback((turn: LocalTurn) => {
    if (turnRef.current !== turn) return;
    turnRef.current = null;
    setLocal(null);
  }, []);

  async function runTurn(
    conversationId: string,
    args: { content?: string; regenerate?: boolean },
    onStarted?: () => void,
  ): Promise<"done" | "rejected" | "failed"> {
    const turn: LocalTurn = {
      conversationId,
      userText: args.content ?? null,
      text: "",
      knownIds: new Set(messages.map((m) => m.id)),
      stopped: false,
    };
    startLocal(turn);
    onStarted?.();
    setNotice(null);

    try {
      const gen = streamFn("respond", { conversationId, model, ...args });
      let result: unknown;
      for (;;) {
        const step = await gen.next();
        if (step.done) {
          result = step.value;
          break;
        }
        if (turnRef.current !== turn || turn.stopped) {
          await gen.return(undefined);
          break;
        }
        turn.text += step.value;
        renderLocal(turn);
      }
      const r = result as { status?: string; errorCode?: string; message?: string } | undefined;
      if (r?.status === "rejected") {
        setNotice(r.message || describeError(r.errorCode).title);
        if (args.content) setInput((cur) => cur || args.content || "");
        return "rejected";
      }
      return "done";
    } catch {
      if (turnRef.current === turn && !turn.stopped) {
        setNotice("The connection stopped before the reply finished. The reply can still complete. Reload the page to see it.");
      }
      return "failed";
    } finally {
      endLocal(turn);
    }
  }

  async function send(text: string) {
    const content = text.trim();
    if (!content || sendingRef.current) return;
    if (content.length > siteConfig.chat.maxInputChars) return;
    if (turnRef.current) {
      setNotice(describeError("BUSY").body);
      return;
    }
    sendingRef.current = true;
    setInput(() => "");

    try {
      let conversationId = currentId;
      let created = false;
      if (!conversationId) {
        try {
          const { id } = await callFn<{ id: string }>("createConversation", { firstMessage: content });
          conversationId = id;
          created = true;
          openConversation(id, "push");
        } catch (err) {
          setInput(() => content);
          setNotice((err as { message?: string })?.message || "The new chat did not start. Try again.");
          return;
        }
      }
      const outcome = await runTurn(conversationId, { content }, () => {
        sendingRef.current = false;
      });
      // A refused first message leaves nothing worth keeping in a new chat.
      if (outcome === "rejected" && created) {
        void reportFailure("The empty chat was not deleted", () =>
          callFn("deleteConversation", { conversationId }),
        ).catch(() => {});
        openConversation(null, "replace");
      }
    } finally {
      sendingRef.current = false;
    }
  }

  function regenerate() {
    if (!currentId || turnRef.current) return;
    void runTurn(currentId, { regenerate: true });
  }

  // Stop whichever reply is streaming in the open conversation: this tab's,
  // or one started in another tab. The server finds the streaming row by
  // conversation, so Stop works before the row has synced to this tab.
  async function stop() {
    if (!currentId) return;
    const conversationId = currentId;
    const row = messages.find((m) => m.role === "assistant" && m.status === "streaming");
    const turn = turnRef.current;
    let content = "";
    if (turn && turn.conversationId === conversationId) {
      turn.stopped = true;
      content = turn.text;
      endLocal(turn);
    } else if (row) {
      content = remoteText.current.get(row.id) ?? row.content;
    }
    for (let attempt = 0; attempt < 3; attempt++) {
      try {
        const r = await reportFailure("The reply did not stop", () =>
          callFn<{ stopped: boolean }>("stopResponse", { conversationId, content }),
        );
        if (r.stopped || row) return;
      } catch {
        return; // reportFailure showed the error.
      }
      // The server may not have inserted the reply row yet.
      await new Promise((res) => setTimeout(res, 700));
    }
  }

  /** Ends this tab's turn when its synced row leaves "streaming". */
  function settle(rowStatus: string | null | undefined) {
    const turn = turnRef.current;
    if (turn && rowStatus && rowStatus !== "streaming") {
      turn.stopped = true;
      endLocal(turn);
    }
  }

  return { local, notice, setNotice, remoteText, send, regenerate, stop, settle };
}
