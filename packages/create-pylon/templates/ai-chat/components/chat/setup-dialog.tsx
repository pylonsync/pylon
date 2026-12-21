"use client";

import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { SetupSteps } from "./setup";

/** The provider setup steps, opened from "No API key" in the header. */
export function SetupDialog({ open, onOpenChange }: { open: boolean; onOpenChange: (open: boolean) => void }) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Add a model provider key</DialogTitle>
          <DialogDescription>
            The server has no API key, so replies are off. Messages you send are still saved.
          </DialogDescription>
        </DialogHeader>
        <SetupSteps />
      </DialogContent>
    </Dialog>
  );
}
