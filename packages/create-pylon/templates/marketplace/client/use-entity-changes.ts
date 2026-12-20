"use client";

import { useEffect, useState } from "react";
import { db } from "@pylonsync/react";

/**
 * A number that changes after any row of `entities` changes in the sync
 * replica. The changes of 150 ms count once, and a steady stream of changes
 * still changes the number every 150 ms.
 */
export function useEntityChanges(entities: string[]): number {
  const [version, setVersion] = useState(0);
  const key = entities.join(",");
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | null = null;
    const bump = () => {
      if (timer) return;
      timer = setTimeout(() => {
        timer = null;
        setVersion((v) => v + 1);
      }, 150);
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
