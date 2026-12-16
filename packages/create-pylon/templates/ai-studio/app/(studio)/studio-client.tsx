"use client";

import { useState } from "react";
import { callFn, db } from "@pylonsync/react";
import { ImagePlus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";
import { Toaster, toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { GenerationCard } from "@/components/studio/generation-card";
import { GenerationDialog } from "@/components/studio/generation-dialog";
import { PromptBar } from "@/components/studio/prompt-bar";
import { siteConfig } from "@/lib/site.config";
import { knownKind, type GenerationKind, type GenerationRow } from "@/lib/studio";

// The studio, rendered only for a signed-in account (the page sends anyone
// else to /login). This file is the only one that talks to Pylon.
// `Generation` is an owner-scoped entity read with `db.useQuery`, so the
// gallery is private to the account and updates live: the generate mutation
// inserts a "pending" row, a background job calls the provider, then sets the
// row to the result. That change syncs to every open tab. The API token stays
// on the server.

export function Studio() {
  const { studio } = siteConfig;
  const { data: generations } = db.useQuery<GenerationRow>("Generation", {
    orderBy: { createdAt: "desc" },
  });
  const [prompt, setPrompt] = useState("");
  const [kind, setKind] = useState<GenerationKind>("image");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [openId, setOpenId] = useState<string | null>(null);

  // The dialog reads the live row, so it shows status changes as they sync.
  const open = generations.find((g) => g.id === openId) ?? null;

  async function generate() {
    const text = prompt.trim();
    if (!text || busy) return;
    setBusy(true);
    setError(null);
    setPrompt("");
    try {
      await callFn("generate", { kind, prompt: text });
    } catch (e) {
      setPrompt((current) => current || text);
      const msg = e instanceof Error ? e.message : "The generation did not start.";
      setError(/INVALID_ARGS/.test(msg) ? "Enter a prompt of 1000 characters or fewer." : msg);
    } finally {
      setBusy(false);
    }
  }

  function reuse(g: GenerationRow) {
    setPrompt(g.prompt);
    setKind(knownKind(g.kind));
    setOpenId(null);
    window.scrollTo({ top: 0, behavior: "smooth" });
  }

  async function remove(g: GenerationRow) {
    await reportFailure("The generation was not deleted", () => db.delete("Generation", g.id));
    setOpenId(null);
    toast("Generation deleted");
  }

  return (
    <div className="mx-auto max-w-5xl px-4 py-8">
      <PromptBar
        prompt={prompt}
        onPromptChange={setPrompt}
        kind={kind}
        kinds={studio.kinds}
        onKindChange={setKind}
        busy={busy}
        error={error}
        placeholder={studio.inputPlaceholder}
        onGenerate={() => void generate()}
      />

      {generations.length === 0 ? (
        <>
          <div className="mt-5 flex flex-wrap gap-2">
            {studio.examples.map((ex) => (
              <Button
                key={ex}
                variant="outline"
                size="sm"
                onClick={() => setPrompt(ex)}
                className="h-auto max-w-full rounded-full px-3 py-1.5 text-left text-[12.5px] font-normal whitespace-normal text-muted-foreground hover:text-foreground"
              >
                {ex}
              </Button>
            ))}
          </div>
          <Empty className="mt-8 border border-dashed">
            <EmptyHeader>
              <EmptyMedia variant="icon">
                <ImagePlus />
              </EmptyMedia>
              <EmptyTitle>No generations yet</EmptyTitle>
              <EmptyDescription>Write a prompt or pick an example. The result shows here.</EmptyDescription>
            </EmptyHeader>
          </Empty>
        </>
      ) : (
        <div className="mt-8 grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
          {generations.map((g) => (
            <GenerationCard key={g.id} g={g} onOpen={() => setOpenId(g.id)} />
          ))}
        </div>
      )}

      <GenerationDialog g={open} onClose={() => setOpenId(null)} onReuse={reuse} onDelete={remove} />
      <Toaster />
    </div>
  );
}
