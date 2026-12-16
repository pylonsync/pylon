"use client";

import { Check, ExternalLink, MoreHorizontal, PanelRight, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";

/**
 * The menu on a queue row. Approve and Reject show only for a pending
 * submission.
 */
export function SubmissionActions({
  name,
  url,
  pending,
  disabled,
  onOpen,
  onApprove,
  onReject,
}: {
  name: string;
  url: string;
  pending: boolean;
  disabled?: boolean;
  onOpen: () => void;
  onApprove: () => void;
  onReject: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button
            variant="ghost"
            size="icon-sm"
            disabled={disabled}
            aria-label={`Actions for ${name}`}
          />
        }
      >
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-48">
        <DropdownMenuItem onSelect={onOpen}>
          <PanelRight />
          View details
        </DropdownMenuItem>
        <DropdownMenuItem onSelect={() => window.open(url, "_blank", "noopener,noreferrer")}>
          <ExternalLink />
          Open the link
        </DropdownMenuItem>
        {pending ? (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuItem onSelect={onApprove}>
              <Check />
              Approve
            </DropdownMenuItem>
            <DropdownMenuItem variant="destructive" onSelect={onReject}>
              <X />
              Reject
            </DropdownMenuItem>
          </>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
