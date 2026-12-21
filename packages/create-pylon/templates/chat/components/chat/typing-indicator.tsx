import { typingLabel } from "@/lib/chat";

/** "Maya is typing" with three rising dots, above the composer. */
export function TypingIndicator({ names }: { names: string[] }) {
  const label = typingLabel(names);
  return (
    <div className="flex h-6 items-center gap-2 px-1 text-[12.5px] text-muted-foreground" aria-live="polite">
      {label ? (
        <>
          <span aria-hidden className="typing-dots inline-flex items-center gap-[3px]">
            <span />
            <span />
            <span />
          </span>
          <span className="truncate">{label}</span>
        </>
      ) : null}
    </div>
  );
}
