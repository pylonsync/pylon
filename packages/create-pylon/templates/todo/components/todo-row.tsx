"use client";

import { MoreHorizontal, Pencil, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Item, ItemActions, ItemContent, ItemMedia, ItemTitle } from "@/components/ui/item";
import { cn } from "@/lib/utils";
import type { Todo } from "@/lib/todos";

/** One todo: a checkbox, the title, and a menu with Edit and Delete. */
export function TodoRow({
  todo,
  onToggle,
  onEdit,
  onDelete,
}: {
  todo: Todo;
  onToggle: (done: boolean) => void;
  onEdit: () => void;
  onDelete: () => void;
}) {
  const checkboxId = `todo-${todo.id}`;
  return (
    <Item variant="outline" size="sm" className="flex-nowrap">
      <ItemMedia>
        <Checkbox
          id={checkboxId}
          checked={todo.done}
          onCheckedChange={(checked) => onToggle(checked === true)}
          aria-label={todo.done ? `Mark ${todo.title} as not done` : `Mark ${todo.title} as done`}
        />
      </ItemMedia>
      <ItemContent className="min-w-0">
        <ItemTitle
          className={cn(
            "line-clamp-none block w-full truncate font-normal",
            todo.done && "text-muted-foreground line-through",
          )}
        >
          <label htmlFor={checkboxId} className="cursor-pointer">
            {todo.title}
          </label>
        </ItemTitle>
      </ItemContent>
      <ItemActions>
        <DropdownMenu>
          <DropdownMenuTrigger
            render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${todo.title}`} />}
          >
            <MoreHorizontal />
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            <DropdownMenuItem onSelect={onEdit}>
              <Pencil />
              Edit
            </DropdownMenuItem>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" onSelect={onDelete}>
              <Trash2 />
              Delete
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </ItemActions>
    </Item>
  );
}
