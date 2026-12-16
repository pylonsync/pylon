"use client";

import { Check, MoreHorizontal, PanelRight, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

/** The menu on a booking row. Cancel opens a confirmation, so it is safe here. */
export function BookingActions({
  customerName,
  status,
  onOpen,
  onConfirm,
  onCancel,
}: {
  customerName: string;
  status: string;
  onOpen: () => void;
  onConfirm: () => void;
  onCancel: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={<Button variant="ghost" size="icon" aria-label={`Actions for ${customerName}`} />}
      >
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-44">
        <DropdownMenuItem onSelect={onOpen}>
          <PanelRight />
          Details
        </DropdownMenuItem>
        {status === "pending" ? (
          <DropdownMenuItem onSelect={onConfirm}>
            <Check />
            Confirm
          </DropdownMenuItem>
        ) : null}
        {status !== "cancelled" ? (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" onSelect={onCancel}>
              <X />
              Cancel booking
            </DropdownMenuItem>
          </>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
