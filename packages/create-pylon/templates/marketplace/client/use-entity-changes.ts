"use client";

import { useEffect, useState } from "react";
import { db } from "@pylonsync/react";

/**
 * A number that changes after any row of `entities` changes in the sync
 * replica. A burst of changes counts once, after 150 ms.
 */
export function useEntityChanges(entities: string[]): number {
  const [version, setVersion] = useState(0);
  const key = entities.join(",");
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | null = null;
    const bump = () => {
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => setVersion((v) => v + 1), 150);
    };
    const stops = key.split(",").map((entity) =>
      db.sync.store.subscribe((changed?: string) => {
        if (!changed || changed === entity) bump();
      }, entity),
    );
    return () => {
      if (timer) clearTimeout(timer);
      for (const stop of stops) stop();
    };
  }, [key]);
  return version;
}
