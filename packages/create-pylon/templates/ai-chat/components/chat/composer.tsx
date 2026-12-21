"use client";

import { useEffect, useLayoutEffect, useRef, type KeyboardEvent, type RefObject } from "react";
import { ArrowUp, Square } from "lucide-react";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupTextarea } from "@/components/ui/input-group";
import { siteConfig } from "@/lib/site.config";
import { ModelPicker } from "./model-picker";

const useIsoLayoutEffect = typeof window === "undefined" ? useEffect : useLayoutEffect;

export interface ComposerProps {
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => void;
  onStop: () => void;
  // A reply is generating: the send button becomes Stop.
  busy: boolean;
  placeholder: string;
  model: string;
  onModelChange: (id: string) => void;
  // Guests see the models outside `guestModels` as needing an account.
  isGuest?: boolean;
  autoFocus?: boolean;
  textareaRef?: RefObject<HTMLTextAreaElement | null>;
}

// The message box. Enter sends, Shift+Enter adds a line, Escape stops a reply.
// Enter during IME composition confirms the composition instead of sending.
export function Composer({
  value,
  onChange,
  onSubmit,
  onStop,
  busy,
  placeholder,
  model,
  onModelChange,
  isGuest = false,
  autoFocus,
  textareaRef,
}: ComposerProps) {
  const ownRef = useRef<HTMLTextAreaElement>(null);
  const ref = textareaRef ?? ownRef;
  const canSend = value.trim().length > 0 && !busy;
  const tooLong = value.length > siteConfig.chat.maxInputChars;

  useIsoLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    el.style.height = "0px";
    el.style.height = `${Math.min(el.scrollHeight, 240)}px`;
  }, [value, ref]);

  function onKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      if (canSend && !tooLong) onSubmit();
    } else if (e.key === "Escape" && busy) {
      e.preventDefault();
      onStop();
    }
  }

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        if (canSend && !tooLong) onSubmit();
      }}
    >
      <InputGroup className="rounded-[1.25rem] bg-card p-1 shadow-soft transition-shadow duration-300 has-[[data-slot=input-group-control]:focus-visible]:shadow-float dark:bg-card">
        <InputGroupTextarea
          ref={ref}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          onKeyDown={onKeyDown}
          rows={1}
          autoFocus={autoFocus}
          placeholder={placeholder}
          aria-label="Message"
          enterKeyHint="send"
          className="max-h-60 min-h-[44px] px-3 pt-2.5 text-base leading-[1.6] placeholder:text-muted-foreground sm:text-[15.5px]"
        />
        <InputGroupAddon align="block-end" className="justify-between gap-2 px-2 pb-1.5">
          <ModelPicker value={model} onChange={onModelChange} isGuest={isGuest} />
          <div className="flex items-center gap-3">
            {tooLong ? (
              <span className="text-[12px] text-warn tabular-nums">
                {value.length.toLocaleString()} / {siteConfig.chat.maxInputChars.toLocaleString()}
              </span>
            ) : null}
            {busy ? (
              <InputGroupButton
                size="icon-sm"
                variant="default"
                onClick={onStop}
                aria-label="Stop"
                title="Stop (Esc)"
                className="size-9 rounded-full"
              >
                <Square className="size-3 fill-current" />
              </InputGroupButton>
            ) : (
              <InputGroupButton
                type="submit"
                size="icon-sm"
                variant="default"
                // aria-disabled, not disabled: InputGroup dims itself when any child is disabled.
                aria-disabled={!canSend || tooLong}
                aria-label="Send"
                title="Send (Enter)"
                className="size-9 rounded-full bg-brand text-white hover:bg-brand/90 aria-disabled:cursor-default aria-disabled:bg-muted aria-disabled:text-muted-foreground"
              >
                <ArrowUp className="size-[18px]" />
              </InputGroupButton>
            )}
          </div>
        </InputGroupAddon>
      </InputGroup>
    </form>
  );
}
