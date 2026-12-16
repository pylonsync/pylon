"use client";

import { useState } from "react";
import { Link } from "@pylonsync/react";
import { ExternalLink, Link2, MoreHorizontal, Trash2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { ConfirmDialog } from "./confirm-dialog";

/** The "…" menu on a post: open it, copy its link, and delete it when it is yours. */
export function PostMenu({
  postId,
  mine,
  onCopyLink,
  onDelete,
}: {
  postId: string;
  mine: boolean;
  onCopyLink: () => void;
  onDelete: () => Promise<void>;
}) {
  const [confirming, setConfirming] = useState(false);
  return (
    <>
      <DropdownMenu>
        <DropdownMenuTrigger render={<Button variant="ghost" size="icon-sm" aria-label="More options" />}>
          <MoreHorizontal />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="w-44">
          <DropdownMenuItem render={<Link href={`/p/${postId}`} />}>
            <ExternalLink />
            Go to post
          </DropdownMenuItem>
          <DropdownMenuItem onSelect={onCopyLink}>
            <Link2 />
            Copy link
          </DropdownMenuItem>
          {mine ? (
            <>
              <DropdownMenuSeparator />
              <DropdownMenuItem variant="destructive" onSelect={() => setConfirming(true)}>
                <Trash2 />
                Delete
              </DropdownMenuItem>
            </>
          ) : null}
        </DropdownMenuContent>
      </DropdownMenu>
      {mine ? (
        <ConfirmDialog
          open={confirming}
          onOpenChange={setConfirming}
          title="Delete this post?"
          description="The photo, its likes, and its comments go away for everyone."
          onConfirm={onDelete}
        />
      ) : null}
    </>
  );
}
