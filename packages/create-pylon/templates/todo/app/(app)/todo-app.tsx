"use client";

import { useEffect, useRef, useSyncExternalStore } from "react";
import { db, useOutbox, useSyncStatus } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { TodoComposer } from "@/components/todo-composer";
import { TodoList, TodoListSkeleton } from "@/components/todo-list";
import { OutboxNotice } from "@/components/outbox-notice";
import { isOffline, isQueued, sortTodos, supersededWrites, writeOutcome, type Todo } from "@/lib/todos";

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

  // Writes that wait for the server, each with what to do once it applies them.
  const watched = useRef<Array<{ ids: string[]; applied: () => void }>>([]);
  useEffect(() => {
    watched.current = watched.current.filter((w) => {
      const outcome = writeOutcome(w.ids, { pending: outbox.pending, failed: outbox.failed });
      if (outcome === "applied") w.applied();
      return outcome === "pending";
    });
  }, [outbox.pending, outbox.failed]);

  /**
   * Runs a write. Once the server applies it, the failed writes it replaces
   * are dismissed, so their Retry cannot undo it. `db.update` and
   * `db.delete` also resolve when the write is only queued on this device,
   * so the dismiss waits for the server. Only failed writes made before this
   * one are dismissed: a later write can fail after this one is applied.
   */
  function write(rowId: string, fields: string[] | null, start: () => Promise<void>): Promise<void> {
    const box = db.sync.outbox();
    const before = new Set([...box.pending, ...box.failed].map((w) => w.id));
    const done = start();
    // The write is in the queue now: `db.update` and `db.delete` queue it
    // before they return.
    const ids = db.sync
      .outbox()
      .pending.filter((w) => w.rowId === rowId && !before.has(w.id))
      .map((w) => w.id);
    return done.then(() => {
      const retire = () => {
        for (const id of supersededWrites(db.sync.outbox().failed, rowId, fields, before)) outbox.dismiss(id);
      };
      const outcome = writeOutcome(ids, db.sync.outbox());
      if (outcome === "applied") retire();
      else if (outcome === "pending") watched.current.push({ ids, applied: retire });
    });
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
