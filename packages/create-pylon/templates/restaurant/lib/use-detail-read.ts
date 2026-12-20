"use client";

import { useEffect, useRef } from "react";

export type DetailAnswer<T> = { authorized: true; row: T | null } | { authorized: false };

export interface DetailReadOptions<T extends { id: string }> {
  /** The ids open now, for example in a sheet and a dialog. Undefined: none. */
  ids: Array<string | undefined>;
  /** The loaded list rows, or null while the list loads. */
  rows: T[] | null;
  /** Reads one row by id through an owner query. */
  read: (id: string) => Promise<DetailAnswer<T>>;
  /** The row was read. Null: it no longer exists. */
  onRow: (id: string, row: T | null) => void;
  /** The owner query refused the read. */
  onRefused: (id: string) => void;
  /** The read failed. */
  onFailed: (id: string, error: unknown) => void;
}

/**
 * Reads each open row that is not in the loaded rows by id, so a change from
 * another tab shows in the sheet and the dialog too. The read runs again each
 * time the rows change.
 *
 * One read per id runs at a time, and a sheet and a dialog with the same row
 * share it, so each answer is handled once. A change during a read starts one
 * more read when it ends. The answers for one id arrive in order, so an older
 * answer cannot replace a newer one, and frequent list changes do not drop
 * every answer.
 */
export function useDetailRead<T extends { id: string }>(opts: DetailReadOptions<T>): void {
  const latest = useRef(opts);
  latest.current = opts;
  const running = useRef(new Set<string>());
  const again = useRef(new Set<string>());

  const missing = (id: string) => {
    const { ids, rows } = latest.current;
    return rows !== null && ids.includes(id) && !rows.some((r) => r.id === id);
  };

  const start = (id: string) => {
    if (running.current.has(id)) {
      again.current.add(id);
      return;
    }
    running.current.add(id);
    void latest.current
      .read(id)
      .then((answer) => {
        if (answer.authorized) latest.current.onRow(id, answer.row);
        else latest.current.onRefused(id);
      })
      .catch((err) => latest.current.onFailed(id, err))
      .finally(() => {
        running.current.delete(id);
        if (again.current.delete(id) && missing(id)) start(id);
      });
  };

  const key = [...new Set(opts.ids.filter((id): id is string => !!id))].join(",");
  useEffect(() => {
    if (!key) return;
    for (const id of key.split(",")) if (missing(id)) start(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [opts.rows, key]);
}
