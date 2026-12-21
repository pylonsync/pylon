"use client";

import { useEffect, useState } from "react";
import { CheckCheck, ListTodo } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ItemGroup } from "@/components/ui/item";
import { Skeleton } from "@/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { EmptyState } from "@/components/empty-state";
import { TodoRow } from "@/components/todo-row";
import { ConfirmDialog, EditTodoDialog } from "@/components/todo-dialogs";
import { countTodos, filterTodos, FILTERS, type Todo, type TodoFilter } from "@/lib/todos";

const EMPTY: Record<TodoFilter, { title: string; description: string }> = {
  all: { title: "No todos", description: "Add a todo above. Open a second tab to see it sync." },
  active: { title: "No active todos", description: "Every todo is done." },
  done: { title: "No done todos", description: "Select the box on a todo to mark it done." },
};

/**
 * The todos in three tabs (All, Active, Done) with a count on each, and the
 * dialogs that edit and delete them.
 */
export function TodoList({
  todos,
  onToggle,
  onRename,
  onDelete,
  onClearDone,
}: {
  todos: Todo[];
  onToggle: (todo: Todo, done: boolean) => void;
  onRename: (todo: Todo, title: string) => Promise<void>;
  onDelete: (todo: Todo) => Promise<void>;
  onClearDone: (done: Todo[]) => Promise<void>;
}) {
  const [filter, setFilter] = useState<TodoFilter>("all");
  const counts = countTodos(todos);
  const byId = (id: string | null) => (id === null ? undefined : todos.find((t) => t.id === id));

  // Each dialog stores the id it was opened for. A save or delete that
  // finishes closes its dialog only if the dialog still belongs to that id,
  // so a late answer cannot close a dialog the person opened since.
  const [editId, setEditId] = useState<string | null>(null);
  const [deleteId, setDeleteId] = useState<string | null>(null);
  // The ids that Clear done was opened with.
  const [clearIds, setClearIds] = useState<string[] | null>(null);
  // The id or ids whose delete is in flight. db.delete removes the rows at
  // once, so the dialog stays open on this, not on the rows.
  const [deleting, setDeleting] = useState<string | null>(null);
  const [clearing, setClearing] = useState<Todo[] | null>(null);
  // The last todo shown in the edit and delete dialogs, so the text does not
  // change during the close animation.
  const [shown, setShown] = useState<Todo | null>(null);

  const closeIf = (setter: (fn: (cur: string | null) => string | null) => void, id: string | null) =>
    setter((cur) => (cur === id ? null : cur));

  // The edit and delete dialogs close when another tab deletes their todo.
  const editTodo = byId(editId);
  const deleteTodo = byId(deleteId);
  // Clear done deletes only the todos that are still done. Another tab can
  // mark one active while the dialog is open.
  const clearNow = clearIds ? todos.filter((t) => t.done && clearIds.includes(t.id)) : [];
  const clearList = clearing ?? clearNow;

  // A dialog whose todos are gone forgets its ids, so a row that comes back
  // later does not open it again.
  const editGone = editId !== null && editTodo === undefined;
  const deleteGone = deleteId !== null && deleteTodo === undefined && deleting !== deleteId;
  const clearGone = clearIds !== null && clearing === null && clearNow.length === 0;
  useEffect(() => {
    if (editGone) setEditId(null);
    if (deleteGone) setDeleteId(null);
    if (clearGone) setClearIds(null);
  }, [editGone, deleteGone, clearGone]);

  return (
    <>
      <Tabs
        value={filter}
        onValueChange={(next) => setFilter(next as TodoFilter)}
        className="gap-3"
      >
        <div className="flex items-center justify-between gap-2">
          <TabsList aria-label="Filter todos">
            {FILTERS.map((option) => (
              <TabsTrigger key={option.id} value={option.id} className="px-2.5">
                {option.label}
                <span className="tabular-nums text-xs text-muted-foreground">
                  {counts[option.id]}
                </span>
              </TabsTrigger>
            ))}
          </TabsList>
          {counts.done > 0 ? (
            <Button
              variant="ghost"
              size="sm"
              onClick={() => setClearIds(filterTodos(todos, "done").map((t) => t.id))}
            >
              <CheckCheck />
              Clear done
            </Button>
          ) : null}
        </div>

        {FILTERS.map((option) => {
          const shown = filterTodos(todos, option.id);
          return (
            <TabsContent key={option.id} value={option.id}>
              {shown.length === 0 ? (
                <EmptyState
                  icon={<ListTodo />}
                  title={EMPTY[option.id].title}
                  description={EMPTY[option.id].description}
                  className="border border-dashed"
                />
              ) : (
                <ItemGroup aria-label={`${option.label} todos`} className="gap-2">
                  {shown.map((todo) => (
                    <TodoRow
                      key={todo.id}
                      todo={todo}
                      onToggle={(next) => onToggle(todo, next)}
                      onEdit={() => {
                        setShown(todo);
                        setEditId(todo.id);
                      }}
                      onDelete={() => {
                        setShown(todo);
                        setDeleteId(todo.id);
                      }}
                    />
                  ))}
                </ItemGroup>
              )}
            </TabsContent>
          );
        })}
      </Tabs>

      <EditTodoDialog
        title={editTodo?.title ?? shown?.title ?? ""}
        open={editTodo !== undefined}
        onOpenChange={(open) => {
          if (!open) closeIf(setEditId, editId);
        }}
        onSave={async (title) => {
          if (!editTodo) return;
          const id = editTodo.id;
          await onRename(editTodo, title);
          closeIf(setEditId, id);
        }}
      />

      <ConfirmDialog
        open={deleteTodo !== undefined || (deleting !== null && deleting === deleteId)}
        onOpenChange={(open) => {
          if (!open) closeIf(setDeleteId, deleteId);
        }}
        title="Delete this todo?"
        quote={deleteTodo?.title ?? shown?.title ?? ""}
        description="The todo is removed from every device. You cannot undo this."
        action="Delete"
        pendingAction="Deleting…"
        onConfirm={async () => {
          const todo = deleteTodo;
          if (!todo) return;
          setDeleting(todo.id);
          try {
            await onDelete(todo);
          } finally {
            setDeleting(null);
          }
        }}
      />

      <ConfirmDialog
        open={clearIds !== null && (clearing !== null || clearNow.length > 0)}
        onOpenChange={(open) => {
          if (!open) setClearIds(null);
        }}
        title={`Delete ${clearList.length} done ${clearList.length === 1 ? "todo" : "todos"}?`}
        description="The done todos are removed from every device. You cannot undo this."
        action="Delete"
        pendingAction="Deleting…"
        onConfirm={async () => {
          const list = clearNow;
          if (list.length === 0) return;
          setClearing(list);
          try {
            await onClearDone(list);
          } finally {
            setClearing(null);
          }
        }}
      />
    </>
  );
}

/** Three rows in the shape of the list. */
export function TodoListSkeleton() {
  return (
    <div className="flex flex-col gap-3" aria-busy="true">
      <Skeleton className="h-8 w-56" />
      {[0, 1, 2].map((row) => (
        <div key={row} className="flex h-12 items-center gap-3 rounded-lg border px-3">
          <Skeleton className="size-4" />
          <Skeleton className="h-4 flex-1" />
        </div>
      ))}
    </div>
  );
}
