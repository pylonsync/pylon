"use client";

import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { LoginCard } from "./LoginCard";

/** The demo sign-in in a dialog, for a write that needs an account. */
export function SignInDialog({
  open,
  onOpenChange,
  title,
  blurb,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  blurb: string;
}) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="p-0 sm:max-w-sm">
        <DialogTitle className="sr-only">{title}</DialogTitle>
        <DialogDescription className="sr-only">{blurb}</DialogDescription>
        <LoginCard
          title={title}
          blurb={blurb}
          onDone={() => onOpenChange(false)}
          className="max-w-none border-0 bg-transparent shadow-none ring-0"
        />
      </DialogContent>
    </Dialog>
  );
}
