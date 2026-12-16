"use client";

import { db } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { TodoComposer } from "@/components/todo-composer";
import { TodoList, TodoListSkeleton } from "@/components/todo-list";
import { sortTodos, type Todo } from "@/lib/todos";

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

  function toggle(todo: Todo, done: boolean) {
    db.update("Todo", todo.id, { done }).catch((err: unknown) => {
      toast.error("The todo was not changed", { description: message(err) });
    });
  }

  async function rename(todo: Todo, title: string) {
    try {
      await db.update("Todo", todo.id, { title });
      toast("Todo saved", { description: title });
    } catch (err) {
      toast.error("The todo was not saved", { description: message(err) });
      throw err;
    }
  }

  async function remove(todo: Todo) {
    try {
      await db.delete("Todo", todo.id);
      toast("Todo deleted", { description: todo.title });
    } catch (err) {
      toast.error("The todo was not deleted", { description: message(err) });
      throw err;
    }
  }

  async function clearDone(done: Todo[]) {
    try {
      await Promise.all(done.map((todo) => db.delete("Todo", todo.id)));
      toast(`${done.length} ${done.length === 1 ? "todo" : "todos"} deleted`);
    } catch (err) {
      toast.error("Some todos were not deleted", { description: message(err) });
      throw err;
    }
  }

  return (
    <div className="flex flex-col gap-5">
      <TodoComposer onAdd={add} />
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
