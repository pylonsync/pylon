"use client";

import { Button } from "@/components/ui/button";

/** Shows more rows of a list. */
export function ShowMore({ onClick }: { onClick: () => void }) {
  return (
    <div className="flex justify-center pt-4">
      <Button variant="outline" className="rounded-full" onClick={onClick}>
        Show more
      </Button>
    </div>
  );
}
