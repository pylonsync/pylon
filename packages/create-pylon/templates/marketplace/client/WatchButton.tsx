"use client";

import { useEffect, useState, type MouseEvent } from "react";
import { db } from "@pylonsync/react";
import { Heart } from "lucide-react";
import { Button } from "@/components/ui/button";
import { reportFailure } from "@/lib/report-failure";
import { cn } from "@/lib/utils";
import { bootClient, readIdentity, type Watch } from "./market";

// Heart toggle that saves a listing to your private watchlist. Self-contained
// (no provider needed): boots the client, reads identity, and toggles the
// Watch row with optimistic db.insert / db.delete; the live query below flips
// the fill instantly. Signed-out visitors are sent to the sign-in card on
// /me. The mounted gate keeps db.useQuery off the SSR pass.
export function WatchButton(props: {
  listingId: string;
  listingTitle: string;
  className?: string;
}) {
  const [mounted, setMounted] = useState(false);
  useEffect(() => {
    bootClient();
    setMounted(true);
  }, []);
  if (!mounted) return null;
  return <Inner {...props} />;
}

function Inner({
  listingId,
  listingTitle,
  className,
}: {
  listingId: string;
  listingTitle: string;
  className?: string;
}) {
  const [identity, setIdentity] = useState(() => readIdentity());
  useEffect(() => {
    const on = () => setIdentity(readIdentity());
    window.addEventListener("pylon-auth-changed", on);
    window.addEventListener("storage", on);
    return () => {
      window.removeEventListener("pylon-auth-changed", on);
      window.removeEventListener("storage", on);
    };
  }, []);

  // Policy scopes reads to the caller, so this returns only MY watch (if any)
  // for this listing.
  const { data } = db.useQuery<Watch>("Watch", {});
  const mine = identity
    ? data?.find(
        (watch) =>
          watch.userId === identity.userId && watch.listingId === listingId,
      )
    : undefined;
  const watched = !!mine;

  function toggle(e: MouseEvent) {
    // Stop the click from bubbling into the surrounding card link.
    e.preventDefault();
    e.stopPropagation();
    if (!identity) {
      // Watchlists belong to an account; the dashboard shows the sign-in card.
      window.location.assign("/me");
      return;
    }
    if (mine) {
      void reportFailure("The listing was not removed from your watchlist", () => db.delete("Watch", mine.id)).catch(
        () => {},
      );
    } else {
      void reportFailure("The listing was not saved to your watchlist", () =>
        db.insert("Watch", { userId: identity.userId, listingId, listingTitle }),
      ).catch(() => {});
    }
  }

  return (
    <Button
      variant="ghost"
      size="icon-lg"
      onClick={toggle}
      aria-pressed={watched}
      aria-label={watched ? "Remove from watchlist" : "Save to watchlist"}
      className={cn(
        "rounded-full bg-white/92 text-neutral-900 shadow-[var(--shadow-float)] backdrop-blur hover:bg-white hover:text-neutral-900 active:scale-90 aria-pressed:bg-white dark:hover:bg-white",
        className,
      )}
    >
      <Heart
        aria-hidden="true"
        strokeWidth={1.75}
        className={cn(
          "size-[17px] transition-[color,fill,scale] duration-300 ease-[var(--ease-out-soft)]",
          watched ? "scale-100 fill-signal text-signal" : "scale-95 fill-transparent text-neutral-900",
        )}
      />
    </Button>
  );
}
