"use client";

import { SquarePen, TriangleAlert, X } from "lucide-react";
import { Alert, AlertAction, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";

/** A message about the last send, above the composer. */
export function Notice({ text, onDismiss }: { text: string; onDismiss: () => void }) {
  return (
    <Alert className="msg-in mb-2 bg-warn-soft pr-12">
      <TriangleAlert />
      <AlertDescription className="text-[13.5px] text-foreground">{text}</AlertDescription>
      <AlertAction>
        <Button variant="ghost" size="icon-xs" onClick={onDismiss} aria-label="Dismiss">
          <X />
        </Button>
      </AlertAction>
    </Alert>
  );
}

/** Shown in place of the composer on a read-only example conversation. */
export function ExampleBar({ onNew }: { onNew: () => void }) {
  return (
    <Card size="sm" className="rounded-2xl shadow-soft">
      <CardContent className="flex flex-col gap-3 sm:flex-row sm:items-center">
        <p className="flex-1 text-[13.5px] leading-relaxed text-muted-foreground">
          This is an example conversation for the template. No model wrote it. You cannot reply to it.
        </p>
        <Button onClick={onNew} className="shrink-0 rounded-full">
          <SquarePen />
          New chat
        </Button>
      </CardContent>
    </Card>
  );
}
