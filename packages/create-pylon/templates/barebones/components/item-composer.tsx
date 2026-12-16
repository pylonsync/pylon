"use client";

import { useState, type FormEvent } from "react";
import { Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

/**
 * The input that adds an item. The text clears at once. If `onAdd` rejects,
 * the text comes back, unless the person typed something new in the meantime.
 */
export function ItemComposer({
  onAdd,
}: {
  onAdd: (text: string) => Promise<void>;
}) {
  const [text, setText] = useState("");

  async function submit(event: FormEvent) {
    event.preventDefault();
    const value = text.trim();
    if (!value) return;
    setText("");
    try {
      await onAdd(value);
    } catch {
      setText((current) => current || value);
    }
  }

  return (
    <form onSubmit={submit} className="flex items-center gap-2">
      <Input
        value={text}
        onChange={(event) => setText(event.target.value)}
        placeholder="Add an item"
        aria-label="Item"
        autoComplete="off"
        className="h-9"
      />
      <Button type="submit" size="lg" disabled={!text.trim()}>
        <Plus />
        Add
      </Button>
    </form>
  );
}
