"use client";

import { Check, Mail, MoreHorizontal, Undo2, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemSeparator,
  ItemTitle,
} from "@/components/ui/item";
import type { InquiryRow } from "@/lib/agency";
import { INQUIRY_STATUS, statusInfo } from "@/lib/studio";
import { StatusBadge } from "./status-badge";

/** Leads from the contact form, with Book and a menu for the rest. */
export function InquiryList({
  inquiries,
  busyId,
  onBook,
  onDecline,
}: {
  inquiries: InquiryRow[];
  busyId: string | null;
  onBook: (inquiry: InquiryRow) => void;
  /** Declines a new lead, or releases a booked one. */
  onDecline: (inquiry: InquiryRow) => void;
}) {
  return (
    <ItemGroup className="rounded-xl border">
      {inquiries.map((inquiry, index) => {
        const status = statusInfo(INQUIRY_STATUS, inquiry.status);
        const meta = [inquiry.email, inquiry.company, inquiry.projectType, inquiry.budget].filter(Boolean).join(" · ");
        const busy = busyId === inquiry.id;
        return (
          <div key={inquiry.id}>
            {index > 0 ? <ItemSeparator /> : null}
            <Item className="items-start rounded-none px-4 py-3.5">
              <ItemContent className="min-w-0">
                <ItemTitle className="flex-wrap">
                  {inquiry.name}
                  <StatusBadge label={status.label} tone={status.tone} />
                </ItemTitle>
                <ItemDescription className="truncate">{meta}</ItemDescription>
                {inquiry.message ? (
                  <p className="mt-1 line-clamp-2 text-sm text-muted-foreground">{inquiry.message}</p>
                ) : null}
              </ItemContent>
              <ItemActions>
                {inquiry.status !== "booked" ? (
                  <Button size="sm" disabled={busy} onClick={() => onBook(inquiry)}>
                    <Check />
                    Book
                  </Button>
                ) : null}
                <DropdownMenu>
                  <DropdownMenuTrigger
                    render={<Button variant="ghost" size="icon-sm" aria-label={`More actions for ${inquiry.name}`} />}
                  >
                    <MoreHorizontal />
                  </DropdownMenuTrigger>
                  <DropdownMenuContent align="end" className="w-48">
                    <DropdownMenuItem render={<a href={`mailto:${inquiry.email}`} />}>
                      <Mail />
                      Send an email
                    </DropdownMenuItem>
                    {inquiry.status !== "declined" ? (
                      <>
                        <DropdownMenuSeparator />
                        <DropdownMenuItem disabled={busy} onSelect={() => onDecline(inquiry)}>
                          {inquiry.status === "booked" ? <Undo2 /> : <X />}
                          {inquiry.status === "booked" ? "Release the slot" : "Decline"}
                        </DropdownMenuItem>
                      </>
                    ) : null}
                  </DropdownMenuContent>
                </DropdownMenu>
              </ItemActions>
            </Item>
          </div>
        );
      })}
    </ItemGroup>
  );
}
