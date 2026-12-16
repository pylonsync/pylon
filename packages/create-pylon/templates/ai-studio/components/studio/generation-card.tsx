"use client";

import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { relativeTime, type GenerationRow } from "@/lib/studio";
import { Media } from "./media";

/** One tile in the gallery. Opens the generation's details. */
export function GenerationCard({ g, onOpen }: { g: GenerationRow; onOpen: () => void }) {
  return (
    <Button
      variant="outline"
      onClick={onOpen}
      aria-label={`Open ${g.kind}: ${g.prompt}`}
      className="group h-auto w-full min-w-0 flex-col items-stretch gap-0 overflow-hidden rounded-2xl bg-card p-0 text-left font-normal whitespace-normal hover:bg-card hover:shadow-md dark:bg-card"
    >
      <div className="relative grid aspect-square place-items-center overflow-hidden bg-paper">
        <Media g={g} />
        {g.demo && g.status === "done" ? (
          <Badge variant="outline" className="absolute top-2 left-2 border-dashed bg-background/85 text-muted-foreground">
            Demo
          </Badge>
        ) : null}
        <Badge variant="outline" className="absolute top-2 right-2 bg-background/85 capitalize text-muted-foreground backdrop-blur">
          {g.kind}
        </Badge>
      </div>
      <div className="flex min-w-0 items-center justify-between gap-2 p-3">
        <p className="line-clamp-1 min-w-0 text-[13px] text-muted-foreground">{g.prompt}</p>
        <span className="shrink-0 text-[11px] text-muted-foreground/80">{relativeTime(g.createdAt)}</span>
      </div>
    </Button>
  );
}
