/** How much of a run's transcript a turn sends to the model. */

/** Default for `maxHistoryChars`: about 100,000 tokens. */
export const DEFAULT_MAX_HISTORY_CHARS = 400_000;

interface Message {
  role: string;
  content: unknown;
}

function sizeOf(message: Message): number {
  return typeof message.content === "string"
    ? message.content.length
    : (JSON.stringify(message.content) ?? "").length;
}

/** Whether a turn starts here: a user message that answers no tool call. */
function startsTurn(message: Message): boolean {
  if (message.role === "assistant") return false;
  if (!Array.isArray(message.content)) return true;
  return !message.content.some(
    (block) => (block as { type?: string } | null)?.type === "tool_result",
  );
}

/** Where the newest turns begin that together stay within `maxChars`. The
 *  newest turn is always whole, whatever its size. `null` when the turn that
 *  the first message belongs to is not complete in `messages`, and older
 *  messages can change the answer. */
function firstTurnWithin(messages: Message[], maxChars: number): number | null {
  let chars = 0;
  let start: number | null = null;
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    chars += sizeOf(messages[i]);
    if (start !== null && chars > maxChars) return start;
    if (startsTurn(messages[i])) {
      start = i;
      if (chars > maxChars) return start;
    }
  }
  return null;
}

/** `messages` without the oldest complete turns, so the rest stays within
 *  `maxChars`. */
export function fitHistory<M extends Message>(messages: M[], maxChars: number): M[] {
  const start = firstTurnWithin(messages, maxChars);
  return start === null || start === 0 ? messages : messages.slice(start);
}

/** Read a transcript from its newest message back, page by page, until it
 *  holds what {@link fitHistory} keeps. `page` returns the messages before `seq`
 *  (`null`: the newest ones), newest first. */
export async function readRecentTurns<M extends Message & { seq?: unknown }>(
  page: (before: number | null, limit: number) => Promise<M[]>,
  maxChars: number,
): Promise<M[]> {
  const limit = 50;
  let messages: M[] = [];
  let before: number | null = null;
  for (;;) {
    const older: M[] = await page(before, limit);
    messages = [...older.slice().reverse(), ...messages];
    if (firstTurnWithin(messages, maxChars) !== null || older.length < limit) {
      return fitHistory(messages, maxChars);
    }
    before = Number(older[older.length - 1].seq);
  }
}
