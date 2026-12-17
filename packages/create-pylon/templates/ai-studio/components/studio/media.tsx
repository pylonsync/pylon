"use client";

import { PanelsTopLeft } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Spinner } from "@/components/ui/spinner";
import type { GenerationRow } from "@/lib/studio";

/** The result of a generation, or its progress, failure, or a note when no provider is set. */
export function Media({ g, full }: { g: GenerationRow; full?: boolean }) {
  if (g.status === "pending" || g.status === "processing") {
    return (
      <div className="flex flex-col items-center gap-2 py-10 text-muted-foreground">
        <Spinner className="size-6 text-brand" />
        <span className="text-[12px]">{g.status === "processing" ? "Generating…" : "In the queue…"}</span>
      </div>
    );
  }
  if (g.status === "failed") {
    return <div className="px-5 py-10 text-center text-[12px] text-destructive">{g.error || "The generation failed."}</div>;
  }
  if (g.kind === "image" && g.resultUrl) {
    return (
      <img
        src={g.resultUrl}
        alt={g.prompt}
        className={full ? "max-h-[50dvh] max-w-full w-auto object-contain" : "size-full object-cover"}
      />
    );
  }
  if (g.kind === "audio") {
    return g.resultUrl ? (
      <div className="w-full px-5 py-8">
        <AudioWave />
        <audio controls src={g.resultUrl} className="mt-3 w-full" />
      </div>
    ) : (
      <DemoNote text="Add REPLICATE_API_TOKEN to generate real audio." />
    );
  }
  if (g.kind === "video") {
    return g.resultUrl ? (
      <video controls src={g.resultUrl} className={full ? "max-h-[50dvh] max-w-full w-auto" : "size-full object-cover"} />
    ) : (
      <DemoNote text="Add REPLICATE_API_TOKEN to generate real video." />
    );
  }
  return <DemoNote text="No result." />;
}

/** A neutral badge; the dot shows the status color. */
export function StatusBadge({ status, demo }: { status: string; demo: boolean }) {
  if (status === "done" && demo) {
    return (
      <Badge variant="outline" className="border-dashed text-muted-foreground">
        Demo
      </Badge>
    );
  }
  const dot = status === "done" ? "bg-green-500" : status === "failed" ? "bg-red-500" : "bg-amber-500";
  const label = { done: "Done", failed: "Failed", pending: "Queued", processing: "Generating" }[status] ?? status;
  return (
    <Badge variant="outline" className="gap-1.5 text-muted-foreground">
      <span aria-hidden className={"size-1.5 rounded-full " + dot} />
      {label}
    </Badge>
  );
}

function DemoNote({ text }: { text: string }) {
  return (
    <div className="flex flex-col items-center gap-2 px-5 py-10 text-center text-muted-foreground">
      <PanelsTopLeft className="size-6" strokeWidth={1.5} aria-hidden />
      <span className="text-[12px] leading-snug">{text}</span>
    </div>
  );
}

function AudioWave() {
  return (
    <div className="flex items-end justify-center gap-1" aria-hidden>
      {[10, 22, 14, 28, 18, 26, 12].map((h, i) => (
        <span key={i} className="w-1.5 rounded-full bg-brand/60" style={{ height: h }} />
      ))}
    </div>
  );
}
