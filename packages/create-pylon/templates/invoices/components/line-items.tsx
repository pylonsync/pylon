"use client";

import { useState } from "react";
import { MoreHorizontal, Pencil, Plus, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { LineItemDialog } from "@/components/line-item-dialog";
import type { LineDraft } from "@/components/line-item-form";
import { lineTotalCents, money, quantity, type LineItem } from "@/lib/billing";

export type { LineDraft };

/**
 * The billable lines. On a draft, "Add line" and each row's menu open the line
 * dialog. A sent invoice is a document someone pays against, so its lines are
 * read-only: to correct one, void the invoice and issue another.
 */
export function LineItems({
  items,
  editable,
  onAdd,
  onUpdate,
  onRemove,
}: {
  items: Array<LineItem & { position?: number }>;
  /** False once the invoice leaves draft. */
  editable: boolean;
  onAdd: (draft: LineDraft) => void | Promise<void>;
  onUpdate: (id: string, draft: LineDraft) => void | Promise<void>;
  onRemove: (id: string) => void | Promise<void>;
}) {
  const [dialog, setDialog] = useState<{ open: boolean; line: LineItem | null }>({
    open: false,
    line: null,
  });
  const ordered = [...items].sort(
    (a, b) => (Number(a.position) || 0) - (Number(b.position) || 0),
  );

  return (
    <section aria-labelledby="lines-heading" className="flex flex-col gap-3">
      <div className="flex items-center justify-between gap-2">
        <h2 id="lines-heading" className="text-sm font-semibold">
          Lines
          <span className="tabular ml-1.5 font-normal text-muted-foreground">{ordered.length}</span>
        </h2>
        {editable ? (
          <Button size="sm" variant="outline" onClick={() => setDialog({ open: true, line: null })}>
            <Plus />
            Add line
          </Button>
        ) : null}
      </div>
      <div className="overflow-hidden rounded-xl border bg-card">
        <Table aria-label="Lines" className="table-fixed">
          <TableHeader>
            <TableRow className="hover:bg-transparent">
              <TableHead className="pl-4">Description</TableHead>
              <TableHead className="hidden w-20 text-right sm:table-cell">Qty</TableHead>
              <TableHead className="hidden w-28 text-right sm:table-cell">Unit</TableHead>
              <TableHead className={editable ? "w-28 text-right" : "w-28 pr-4 text-right"}>Amount</TableHead>
              {editable ? (
                <TableHead className="w-12 pr-2">
                  <span className="sr-only">Actions</span>
                </TableHead>
              ) : null}
            </TableRow>
          </TableHeader>
          <TableBody>
            {ordered.length === 0 ? (
              <TableRow className="hover:bg-transparent">
                <TableCell colSpan={editable ? 5 : 4} className="h-20 text-center text-muted-foreground">
                  {editable ? "This draft has no lines. Add the first line." : "This invoice has no lines."}
                </TableCell>
              </TableRow>
            ) : (
              ordered.map((item) => (
                <TableRow key={item.id}>
                  <TableCell className="pl-4 whitespace-normal">
                    {item.description}
                    <span className="tabular block text-xs text-muted-foreground sm:hidden">
                      {quantity(item.quantityMilli)} × {money(item.unitPriceCents)}
                    </span>
                  </TableCell>
                  <TableCell className="tabular hidden text-right text-muted-foreground sm:table-cell">
                    {quantity(item.quantityMilli)}
                  </TableCell>
                  <TableCell className="tabular hidden text-right text-muted-foreground sm:table-cell">
                    {money(item.unitPriceCents)}
                  </TableCell>
                  <TableCell className={editable ? "tabular text-right font-medium" : "tabular pr-4 text-right font-medium"}>
                    {money(lineTotalCents(item))}
                  </TableCell>
                  {editable ? (
                    <TableCell className="pr-2 text-right">
                      <LineActions
                        description={item.description}
                        onEdit={() => setDialog({ open: true, line: item })}
                        onRemove={() => onRemove(item.id)}
                      />
                    </TableCell>
                  ) : null}
                </TableRow>
              ))
            )}
          </TableBody>
        </Table>
      </div>

      <LineItemDialog
        // The dialog closes when the invoice stops being a draft, such as when
        // a teammate sends it.
        open={editable && dialog.open}
        line={dialog.line}
        onOpenChange={(open) => setDialog((current) => ({ ...current, open }))}
        onSave={(draft) => (dialog.line ? onUpdate(dialog.line.id, draft) : onAdd(draft))}
      />
    </section>
  );
}

function LineActions({
  description,
  onEdit,
  onRemove,
}: {
  description: string;
  onEdit: () => void;
  onRemove: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${description}`} />}
      >
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuItem onSelect={onEdit}>
          <Pencil />
          Edit line
        </DropdownMenuItem>
        <DropdownMenuItem variant="destructive" onSelect={onRemove}>
          <Trash2 />
          Remove line
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
