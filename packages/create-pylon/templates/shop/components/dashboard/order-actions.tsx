"use client";

import { MoreHorizontal, PackageCheck, PanelRight, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { canCancel, canFulfill } from "@/lib/shop";

/** The menu on an order row. Cancel opens a confirmation, so it is safe here. */
export function OrderActions({
  label,
  status,
  onOpen,
  onFulfill,
  onCancel,
}: {
  /** Names the order for the trigger's label, such as "2× Fig Candle for Ana". */
  label: string;
  status: string;
  onOpen: () => void;
  onFulfill: () => void;
  onCancel: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger render={<Button variant="ghost" size="icon" aria-label={`Actions for ${label}`} />}>
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-44">
        <DropdownMenuItem onSelect={onOpen}>
          <PanelRight />
          Details
        </DropdownMenuItem>
        {canFulfill(status) ? (
          <DropdownMenuItem onSelect={onFulfill}>
            <PackageCheck />
            Mark fulfilled
          </DropdownMenuItem>
        ) : null}
        {canCancel(status) ? (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" onSelect={onCancel}>
              <X />
              Cancel order
            </DropdownMenuItem>
          </>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
