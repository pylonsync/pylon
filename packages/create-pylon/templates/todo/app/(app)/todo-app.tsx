"use client";

import { useEffect, useRef, useSyncExternalStore } from "react";
import { db, useOutbox, useSyncStatus } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { TodoComposer } from "@/components/todo-composer";
import { TodoList, TodoListSkeleton } from "@/components/todo-list";
import { OutboxNotice } from "@/components/outbox-notice";
import { isOffline, isQueued, replacedFailures, replacedQueued, sortTodos, type Todo } from "@/lib/todos";

// `<EnsureGuest>` mints a guest session (POST /api/auth/guest) on the first
// load, so the list works with no sign-in. Each visitor is their own user,
// and the policy in app.ts keeps their todos private.
export function TodoApp() {
  return (
    <EnsureGuest fallback={<TodoListSkeleton />}>
      <LiveTodos />
    </EnsureGuest>
  );
}

// The only component that touches `db`. `db.useQuery` is a live
// subscription: it re-renders when a todo changes in this tab or another.
// `db.insert`, `db.update` and `db.delete` are optimistic: they change the
// local store at once and roll back if the server refuses the write.
function LiveTodos() {
  const { data, loading } = db.useQuery<Todo>("Todo");
  const todos = sortTodos(data ?? []);
  const outbox = useOutbox();
  // With no network the engine can still report "reconnecting", so the
  // browser's own flag counts too.
  const status = useSyncStatus();
  const offline = isOffline(useOnline(), status);
  const queued = (kind: string, ids: string[]) => isQueued(db.sync.outbox().pending, kind, ids);
  const LATER = "The change syncs when the connection comes back.";

  async function add(title: string) {
    try {
      // No userId is sent: `field.owner()` stamps it from the session on the
      // server and rejects a forged value.
      await db.insert("Todo", { title, done: false });
    } catch (err) {
      toast.error("The todo was not saved", { description: message(err) });
      throw err;
    }
  }

  // Queued writes that a later write replaces. If the server refuses one of
  // them, its failure is dismissed (see `replacedQueued`).
  const replaced = useRef(new Set<string>());
  const { pending, failed, dismiss } = outbox;
  useEffect(() => {
    // A later write replaces these failures, so their Retry cannot undo it.
    // When the later write fails too, only it stays.
    for (const id of replacedFailures({ pending, failed })) dismiss(id);
    for (const id of replaced.current) {
      if (failed.some((w) => w.id === id)) dismiss(id);
      else if (pending.some((w) => w.id === id)) continue;
      replaced.current.delete(id);
    }
  }, [pending, failed, dismiss]);

  /**
   * Runs a write to `rowId` (`fields`, or null for a delete). `start` must
   * queue the write before it returns, as `db.update` and `db.delete` do.
   * The queued writes it replaces are recorded, so a later refusal of one of
   * them does not offer a Retry that would undo this write.
   */
  function write(rowId: string, fields: string[] | null, start: () => Promise<void>): Promise<void> {
    const earlier = db.sync.outbox().pending;
    const done = start();
    for (const id of replacedQueued(earlier, rowId, fields)) replaced.current.add(id);
    return done;
  }

  function toggle(todo: Todo, done: boolean) {
    write(todo.id, ["done"], () => db.update("Todo", todo.id, { done })).catch(
      (err: unknown) => {
        toast.error("The todo was not changed", { description: message(err) });
      },
    );
  }

  async function rename(todo: Todo, title: string) {
    try {
      await write(todo.id, ["title"], () => db.update("Todo", todo.id, { title }));
      if (queued("update", [todo.id])) toast("Todo saved on this device", { description: LATER });
      else toast("Todo saved", { description: title });
    } catch (err) {
      toast.error("The todo was not saved", { description: message(err) });
      throw err;
    }
  }

  async function remove(todo: Todo) {
    try {
      await write(todo.id, null, () => db.delete("Todo", todo.id));
      if (queued("delete", [todo.id])) toast("Todo deleted on this device", { description: LATER });
      else toast("Todo deleted", { description: todo.title });
    } catch (err) {
      toast.error("The todo was not deleted", { description: message(err) });
      throw err;
    }
  }

  async function clearDone(done: Todo[]) {
    try {
      await Promise.all(done.map((todo) => write(todo.id, null, () => db.delete("Todo", todo.id))));
      const label = `${done.length} ${done.length === 1 ? "todo" : "todos"} deleted`;
      if (queued("delete", done.map((t) => t.id))) toast(`${label} on this device`, { description: LATER });
      else toast(label);
    } catch (err) {
      toast.error("Some todos were not deleted", { description: message(err) });
      throw err;
    }
  }

  return (
    <div className="flex flex-col gap-5">
      <TodoComposer onAdd={add} />
      <OutboxNotice
        pending={outbox.pending}
        failed={outbox.failed}
        todos={todos}
        offline={offline}
        // A retry the server refuses again goes back to the failed list.
        onRetry={(id) => void outbox.retry(id).catch(() => {})}
        onDismiss={outbox.dismiss}
      />
      {loading && todos.length === 0 ? (
        <TodoListSkeleton />
      ) : (
        <TodoList
          todos={todos}
          onToggle={toggle}
          onRename={rename}
          onDelete={remove}
          onClearDone={clearDone}
        />
      )}
    </div>
  );
}

function message(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function subscribeOnline(onChange: () => void) {
  window.addEventListener("online", onChange);
  window.addEventListener("offline", onChange);
  return () => {
    window.removeEventListener("online", onChange);
    window.removeEventListener("offline", onChange);
  };
}

/** `navigator.onLine`, updated when the network goes away or comes back. True on the server. */
function useOnline(): boolean {
  return useSyncExternalStore(subscribeOnline, () => navigator.onLine, () => true);
}
