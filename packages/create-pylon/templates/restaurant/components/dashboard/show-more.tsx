"use client";

import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";

/** Loads the next page of a list. */
export function ShowMore({ loading, onClick }: { loading: boolean; onClick: () => void }) {
  return (
    <div className="flex justify-center pt-2">
      <Button variant="outline" disabled={loading} onClick={onClick}>
        {loading ? <Spinner /> : null}
        Show more
      </Button>
    </div>
  );
}
