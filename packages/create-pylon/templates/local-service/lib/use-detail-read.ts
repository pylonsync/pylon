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
 *
 * A result is used only while the row is still open and still not in the
 * loaded rows. A failure, a refusal, or a row that no longer exists ends the
 * reads for that id: no read starts for it until its views close.
 *
 * Call `invalidate(id)` after a change to the row succeeds. A read that
 * started before it can hold the old row, so its answer is dropped, and a new
 * read starts while the row is still missing from the list.
 */
export function useDetailRead<T extends { id: string }>(opts: DetailReadOptions<T>): { invalidate: (id: string) => void } {
  const latest = useRef(opts);
  latest.current = opts;
  const running = useRef(new Set<string>());
  const again = useRef(new Set<string>());
  // A number per id that `invalidate` raises. A read keeps the number it
  // started with, and its answer counts only while the number is the same.
  const epochs = useRef(new Map<string, number>());
  // Ids whose reads ended with a failure, a refusal or a deleted row. The
  // caller closes their views; until the views close, no read starts for them.
  const ended = useRef(new Set<string>());

  const missing = (id: string) => {
    const { ids, rows } = latest.current;
    return rows !== null && ids.includes(id) && !rows.some((r) => r.id === id);
  };

  const start = (id: string) => {
    if (ended.current.has(id)) return;
    if (running.current.has(id)) {
      again.current.add(id);
      return;
    }
    running.current.add(id);
    const epoch = epochs.current.get(id) ?? 0;
    const current = () => epoch === (epochs.current.get(id) ?? 0) && missing(id);
    // A failure, a refusal or a deleted row ends the reads for this id.
    const end = () => {
      ended.current.add(id);
      again.current.delete(id);
    };
    void latest.current
      .read(id)
      .then((answer) => {
        if (!current()) return;
        if (!answer.authorized) {
          end();
          latest.current.onRefused(id);
          return;
        }
        if (answer.row === null) end();
        latest.current.onRow(id, answer.row);
      })
      .catch((err) => {
        if (!current()) return;
        end();
        latest.current.onFailed(id, err);
      })
      .finally(() => {
        running.current.delete(id);
        if (again.current.delete(id) && missing(id)) start(id);
      });
  };

  const invalidate = (id: string) => {
    epochs.current.set(id, (epochs.current.get(id) ?? 0) + 1);
    if (running.current.has(id)) again.current.add(id);
  };

  const key = [...new Set(opts.ids.filter((id): id is string => !!id))].join(",");
  useEffect(() => {
    const open = key ? key.split(",") : [];
    for (const id of [...ended.current]) if (!open.includes(id)) ended.current.delete(id);
    for (const id of open) if (missing(id)) start(id);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [opts.rows, key]);

  return { invalidate };
}
