"use client";

import { useState } from "react";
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
  // The target stays set while its dialog closes, so the text does not
  // change during the close animation.
  const [target, setTarget] = useState<Todo | null>(null);
  const [dialog, setDialog] = useState<"edit" | "delete" | "clear" | null>(null);
  // The done todos when Clear done was chosen: the dialog deletes these.
  const [clearList, setClearList] = useState<Todo[]>([]);
  const counts = countTodos(todos);
  // The edit and delete dialogs close when another tab deletes their todo.
  const targetExists = target !== null && todos.some((t) => t.id === target.id);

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
            <Button variant="ghost" size="sm" onClick={() => {
                setClearList(filterTodos(todos, "done"));
                setDialog("clear");
              }}>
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
                        setTarget(todo);
                        setDialog("edit");
                      }}
                      onDelete={() => {
                        setTarget(todo);
                        setDialog("delete");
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
        title={target?.title ?? ""}
        open={targetExists && dialog === "edit"}
        onOpenChange={(open) => setDialog(open ? "edit" : null)}
        onSave={async (title) => {
          if (!target) return;
          await onRename(target, title);
          setDialog(null);
        }}
      />

      <ConfirmDialog
        open={targetExists && dialog === "delete"}
        onOpenChange={(open) => setDialog(open ? "delete" : null)}
        title="Delete this todo?"
        description={`“${target?.title ?? ""}” is removed from every device. You cannot undo this.`}
        action="Delete"
        pendingAction="Deleting…"
        onConfirm={async () => {
          if (target) await onDelete(target);
        }}
      />

      <ConfirmDialog
        open={dialog === "clear"}
        onOpenChange={(open) => setDialog(open ? "clear" : null)}
        title={`Delete ${clearList.length} done ${clearList.length === 1 ? "todo" : "todos"}?`}
        description="The done todos are removed from every device. You cannot undo this."
        action="Delete"
        pendingAction="Deleting…"
        onConfirm={() => onClearDone(clearList)}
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
