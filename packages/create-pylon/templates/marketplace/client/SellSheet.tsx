"use client";

import { useEffect, useRef, useState, type ReactNode } from "react";
import { db, useRouter } from "@pylonsync/react";
import { Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { SellForm } from "@/components/market/sell-form";
import { parsePrice, type ListingDraft } from "@/lib/catalog";
import { AuthGate, MarketProvider, useIdentity } from "./MarketProvider";
import { makeSlug } from "./market";

async function uploadListingPhoto(file: File): Promise<string> {
  const initResponse = await fetch("/api/files/init", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    // Every buyer sees the listing photo, signed in or not.
    body: JSON.stringify({ filename: file.name, mimeType: file.type, size: file.size, visibility: "public" }),
  });
  if (!initResponse.ok) throw new Error("The upload could not start.");
  const init = (await initResponse.json()) as { assetId: string; uploadUrl: string };

  const uploadResponse = await fetch(init.uploadUrl, {
    method: "PUT",
    headers: { "Content-Type": file.type },
    body: file,
  });
  if (!uploadResponse.ok) throw new Error("The photo did not upload.");

  const confirmResponse = await fetch("/api/files/confirm", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ assetId: init.assetId }),
  });
  if (!confirmResponse.ok) throw new Error("The upload did not finish.");
  return ((await confirmResponse.json()) as { url: string }).url;
}

/** `onPosted` runs after the insert, before the browser moves to the listing. */
function Form({ onPosted }: { onPosted: () => void }) {
  // Rendered inside <AuthGate>, so identity is non-null here.
  const identity = useIdentity();
  const userId = identity?.userId ?? "";
  const name = identity?.name ?? "you";
  const router = useRouter();

  // db.insert writes the listing to the local store at once (it shows in
  // every open browse grid and activity feed) and pushes to the server in
  // the background. `sellerId` is `field.owner()` in app.ts, so the server
  // stamps and verifies it from the session; a forged id is rejected.
  async function post(draft: ListingDraft): Promise<string | null> {
    // SellForm checks the draft with draftProblem before it calls this.
    const value = parsePrice(draft.price) ?? 0;
    const seed = Math.random().toString(36).slice(2, 8);
    const slug = makeSlug(draft.title.trim(), seed);
    try {
      await db.insert("Listing", {
        sellerId: userId,
        sellerName: name,
        location: draft.location.trim(),
        title: draft.title.trim(),
        slug,
        description: draft.description.trim(),
        price: Math.max(0, Math.round(value * 100) / 100),
        category: draft.category,
        condition: draft.condition,
        status: "active",
        imageUrl: draft.imageUrl,
        seed,
        createdAt: new Date().toISOString(),
      });
      onPosted();
      router.push(`/listing/${slug}`);
      return null;
    } catch (e) {
      return (e as Error).message ?? "The listing was not posted.";
    }
  }

  return <SellForm sellerName={name} onUpload={uploadListingPhoto} onSubmit={post} />;
}

/**
 * A button that opens the sell form in a sheet. `defaultOpen` opens it on
 * load, for the /sell page. Signed-out visitors see the demo sign-in first.
 */
export function SellButton({
  defaultOpen = false,
  className,
  children,
}: {
  defaultOpen?: boolean;
  className?: string;
  children?: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  // Each opening of the sheet takes a number. A listing posted from an
  // earlier opening closes the sheet only while that opening still shows, so
  // it cannot close a new draft.
  const opening = useRef(0);
  const show = () => {
    opening.current += 1;
    setOpen(true);
  };
  useEffect(() => {
    if (defaultOpen) show();
  }, [defaultOpen]);
  const shownOpening = opening.current;

  return (
    <>
      <Button className={className ?? "h-10 rounded-full pr-4 pl-3"} onClick={show}>
        {children ?? (
          <>
            <Plus aria-hidden="true" />
            Sell
          </>
        )}
      </Button>
      <Sheet open={open} onOpenChange={(next) => (next ? show() : setOpen(false))}>
        <SheetContent className="w-full sm:max-w-xl lg:max-w-4xl">
          <SheetHeader className="pr-12">
            <SheetTitle className="font-display text-3xl font-normal">Sell an item</SheetTitle>
            <SheetDescription>
              The listing shows on every open browse page when you post it. Offers go to your dashboard.
            </SheetDescription>
          </SheetHeader>
          <div className="px-4 pb-6">
            <MarketProvider>
              <AuthGate
                title="Sign in to list an item"
                blurb="A listing belongs to an account, so offers reach you. The demo account is filled in."
              >
                {/* The header's sheet stays mounted across the move to the listing, so it closes here. */}
                <Form
                  onPosted={() => {
                    if (opening.current === shownOpening) setOpen(false);
                  }}
                />
              </AuthGate>
            </MarketProvider>
          </div>
        </SheetContent>
      </Sheet>
    </>
  );
}
