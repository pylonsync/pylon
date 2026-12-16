"use client";

import { useState, type FormEvent } from "react";
import { ArrowUp } from "lucide-react";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupTextarea } from "@/components/ui/input-group";
import { cn } from "@/lib/utils";

/**
 * The owner's composer. Enter sends, Shift+Enter adds a line. The text goes
 * out from the assistant's number. A failed send keeps the text and shows the
 * error under the field.
 */
export function ThreadComposer({
  name,
  disabled,
  onSend,
}: {
  /** The contact's first name, for the placeholder. */
  name: string;
  /** True when the contact texted STOP. */
  disabled: boolean;
  onSend: (text: string) => Promise<void>;
}) {
  const [text, setText] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const canSend = !disabled && !pending && text.trim() !== "";

  async function submit(e?: FormEvent) {
    e?.preventDefault();
    const value = text.trim();
    if (!value || pending || disabled) return;
    setPending(true);
    setError(null);
    try {
      await onSend(value);
      setText("");
    } catch (err) {
      setError(err instanceof Error ? err.message : "The text did not send.");
    } finally {
      setPending(false);
    }
  }

  return (
    <form onSubmit={submit} className="shrink-0 border-t bg-background px-4 pt-3 pb-[max(1rem,env(safe-area-inset-bottom))] md:px-6">
      <InputGroup className="mx-auto max-w-[720px] rounded-[1.3rem] bg-background py-1 pr-1 pl-2 has-[[data-slot=input-group-control]:focus-visible]:ring-bubble-out/15">
        <InputGroupTextarea
          value={text}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              void submit();
            }
          }}
          rows={1}
          disabled={disabled}
          placeholder={disabled ? "This person texted STOP" : `Text ${name} yourself`}
          aria-label="Message"
          className="max-h-32 min-h-[30px] py-1.5 text-[15px] leading-snug"
        />
        <InputGroupAddon align="inline-end" className="self-end py-0.5 pr-0">
          <InputGroupButton
            type="submit"
            size="icon-sm"
            // aria-disabled, not disabled: InputGroup dims itself when any child is disabled.
            aria-disabled={!canSend}
            aria-label="Send"
            className="size-[30px] rounded-full bg-owner text-white transition-[transform,opacity] duration-300 ease-spring hover:bg-owner active:scale-95 aria-disabled:cursor-default aria-disabled:opacity-30 aria-disabled:active:scale-100"
          >
            <ArrowUp className="size-4" strokeWidth={2.25} />
          </InputGroupButton>
        </InputGroupAddon>
      </InputGroup>
      <p
        role={error ? "alert" : undefined}
        className={cn(
          "mx-auto mt-1.5 max-w-[720px] px-1 text-[11px]",
          error ? "block text-destructive" : "hidden text-muted-foreground md:block",
        )}
      >
        {error ?? "Texts you send here go out from the assistant's number, shown in green."}
      </p>
    </form>
  );
}
