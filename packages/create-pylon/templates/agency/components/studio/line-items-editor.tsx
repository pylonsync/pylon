"use client";

import { Plus, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput, InputGroupText } from "@/components/ui/input-group";
import { money } from "@/lib/agency";
import { EMPTY_ITEM, draftToItem, type ItemDraft } from "@/lib/studio";

/** The lines on an invoice: description, quantity, and unit price, with the total. */
export function LineItemsEditor({
  items,
  onChange,
}: {
  items: ItemDraft[];
  onChange: (items: ItemDraft[]) => void;
}) {
  const update = (index: number, patch: Partial<ItemDraft>) =>
    onChange(items.map((item, i) => (i === index ? { ...item, ...patch } : item)));
  const total = items.map(draftToItem).reduce((sum, item) => sum + Math.round(item.quantity * item.unitCents), 0);

  return (
    <div className="flex flex-col gap-2">
      <ul className="flex flex-col gap-2">
        {items.map((item, index) => (
          <li key={index} className="grid grid-cols-[3.5rem_minmax(0,1fr)_auto] items-center gap-2 max-sm:border-b max-sm:pb-3 max-sm:last:border-0 max-sm:last:pb-0 sm:grid-cols-[minmax(0,1fr)_3.5rem_6.5rem_auto]">
            <Input
              value={item.description}
              placeholder="Description"
              className="col-span-3 sm:col-span-1"
              aria-label={`Line ${index + 1} description`}
              onChange={(event) => update(index, { description: event.target.value })}
            />
            <Input
              inputMode="decimal"
              value={item.quantity}
              aria-label={`Line ${index + 1} quantity`}
              className="text-center tabular-nums"
              onChange={(event) => update(index, { quantity: event.target.value })}
            />
            <InputGroup>
              <InputGroupAddon>
                <InputGroupText>$</InputGroupText>
              </InputGroupAddon>
              <InputGroupInput
                inputMode="decimal"
                value={item.unit}
                placeholder="0.00"
                aria-label={`Line ${index + 1} unit price`}
                className="text-right tabular-nums"
                onChange={(event) => update(index, { unit: event.target.value })}
              />
            </InputGroup>
            <Button
              type="button"
              variant="ghost"
              size="icon-sm"
              disabled={items.length === 1}
              aria-label={`Remove line ${index + 1}`}
              onClick={() => onChange(items.filter((_, i) => i !== index))}
            >
              <X />
            </Button>
          </li>
        ))}
      </ul>
      <div className="flex items-center justify-between">
        <Button type="button" variant="ghost" size="sm" onClick={() => onChange([...items, { ...EMPTY_ITEM }])}>
          <Plus />
          Add a line
        </Button>
        <p className="text-sm text-muted-foreground">
          Total <span className="font-semibold text-foreground tabular-nums">{money(total)}</span>
        </p>
      </div>
    </div>
  );
}
