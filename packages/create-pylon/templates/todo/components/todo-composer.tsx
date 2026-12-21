"use client";

import { useState, type FormEvent } from "react";
import { Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

/**
 * The input that adds a todo. The text clears at once. If `onAdd` rejects,
 * the text comes back, unless the person typed something new in the meantime.
 */
export function TodoComposer({
  onAdd,
}: {
  onAdd: (title: string) => Promise<void>;
}) {
  const [title, setTitle] = useState("");

  async function submit(event: FormEvent) {
    event.preventDefault();
    const value = title.trim();
    if (!value) return;
    setTitle("");
    try {
      await onAdd(value);
    } catch {
      setTitle((current) => current || value);
    }
  }

  return (
    <form onSubmit={submit} className="flex items-center gap-2">
      <Input
        value={title}
        onChange={(event) => setTitle(event.target.value)}
        placeholder="Add a todo"
        aria-label="Todo"
        autoComplete="off"
        className="h-9"
      />
      <Button type="submit" size="lg" disabled={!title.trim()}>
        <Plus />
        Add
      </Button>
    </form>
  );
}
