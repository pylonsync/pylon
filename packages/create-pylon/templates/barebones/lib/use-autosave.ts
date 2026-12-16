"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import type { NoteText } from "@/lib/notes";

export type TextField = keyof NoteText;
const FIELDS: TextField[] = ["title", "body"];

/**
 * - `idle`: nothing was saved since the editor opened.
 * - `saving`: a save is in progress.
 * - `saved`: the server has the text.
 * - `queued`: the text is saved on this device and syncs when the connection comes back.
 * - `failed`: the last save failed. The next edit or blur tries again.
 */
export type SaveState = "idle" | "saving" | "saved" | "queued" | "failed";

/** The result of one save: on the server, or queued on this device. */
export type SaveResult = "saved" | "queued";

interface Options {
  /** The note's text as the live query has it now. */
  remote: NoteText;
  /** Saves the changed fields. Rejects when the save fails. */
  onSave: (patch: Partial<NoteText>) => Promise<SaveResult>;
  /** Milliseconds after the last keystroke before a save. */
  delay?: number;
}

/**
 * Autosave for the note editor.
 *
 * `synced` holds, per field, the last value this editor sent or took from
 * the server. A field is dirty when the draft differs from it. A save sends
 * only the dirty fields.
 *
 * A remote change (another tab) is a new value in `remote` that this editor
 * did not send. It replaces a field only when the user is not in that field
 * and has no unsaved change in it. Otherwise it waits, and applies when the
 * user leaves the field. If the user saves the field first, the user's text
 * wins and the waiting change is dropped.
 */
export function useAutosave({ remote, onSave, delay = 400 }: Options) {
  const [draft, setDraft] = useState<NoteText>(remote);
  const [state, setState] = useState<SaveState>("idle");
  const [focused, setFocused] = useState<TextField | null>(null);

  const draftRef = useRef<NoteText>(remote);
  const syncedRef = useRef<NoteText>({ ...remote });
  // The last `remote` values seen, and the fields with a remote change that
  // is not applied yet.
  const remoteRef = useRef<NoteText>({ ...remote });
  const waiting = useRef<Set<TextField>>(new Set());
  // The fields of the save in progress. A rollback of a failed save can
  // reach `remote` before the save rejects; it must not replace the text.
  const sending = useRef<Set<TextField>>(new Set());
  const focusedRef = useRef<TextField | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const inflight = useRef<Promise<void> | null>(null);
  const discarded = useRef(false);
  const mounted = useRef(true);
  const onSaveRef = useRef(onSave);
  onSaveRef.current = onSave;

  const dirtyPatch = useCallback((): Partial<NoteText> => {
    const patch: Partial<NoteText> = {};
    for (const field of FIELDS) {
      if (draftRef.current[field] !== syncedRef.current[field]) patch[field] = draftRef.current[field];
    }
    return patch;
  }, []);

  const flush = useCallback(async (): Promise<void> => {
    if (timer.current) {
      clearTimeout(timer.current);
      timer.current = null;
    }
    // One save at a time, so the saves reach the server in typing order.
    while (inflight.current) await inflight.current;
    if (discarded.current) return;
    const patch = dirtyPatch();
    if (Object.keys(patch).length === 0) return;

    const before = { ...syncedRef.current };
    // Mark the values as sent now: the optimistic write shows them in
    // `remote` before the server answers, and they must not count as a
    // remote change.
    syncedRef.current = { ...syncedRef.current, ...patch };
    // The user's text replaces a remote change that waited.
    for (const field of FIELDS) {
      if (!(field in patch)) continue;
      waiting.current.delete(field);
      sending.current.add(field);
    }
    if (mounted.current) setState("saving");

    const run = onSaveRef
      .current(patch)
      .then((result) => {
        if (!mounted.current) return;
        setState(Object.keys(dirtyPatch()).length > 0 ? "saving" : result);
      })
      .catch(() => {
        // Make the fields dirty again, so the next flush sends them.
        for (const field of FIELDS) {
          if (field in patch && syncedRef.current[field] === patch[field]) {
            syncedRef.current = { ...syncedRef.current, [field]: before[field] };
          }
        }
        if (mounted.current) setState("failed");
      })
      .finally(() => {
        sending.current.clear();
        if (inflight.current === run) inflight.current = null;
      });
    inflight.current = run;
    await run;
  }, [dirtyPatch]);

  const change = useCallback(
    (field: TextField, value: string) => {
      draftRef.current = { ...draftRef.current, [field]: value };
      setDraft(draftRef.current);
      if (timer.current) clearTimeout(timer.current);
      timer.current = setTimeout(() => void flush(), delay);
    },
    [delay, flush],
  );

  const focus = useCallback((field: TextField) => {
    focusedRef.current = field;
    setFocused(field);
  }, []);

  const blur = useCallback(
    (field: TextField) => {
      if (focusedRef.current === field) {
        focusedRef.current = null;
        setFocused(null);
      }
      void flush();
    },
    [flush],
  );

  /** Drops unsaved changes and stops all saves, for a note that is being deleted. */
  const discard = useCallback(() => {
    discarded.current = true;
    if (timer.current) clearTimeout(timer.current);
    timer.current = null;
  }, []);

  // Apply remote changes to the fields the user is not editing. It runs
  // again when focus changes, so a change that waited during typing applies
  // on blur.
  useEffect(() => {
    let next: NoteText | null = null;
    for (const field of FIELDS) {
      const value = remote[field];
      if (value !== remoteRef.current[field]) {
        remoteRef.current = { ...remoteRef.current, [field]: value };
        // The echo of this editor's own save is not a remote change.
        if (value === syncedRef.current[field]) waiting.current.delete(field);
        else waiting.current.add(field);
      }
      if (!waiting.current.has(field)) continue;
      const dirty = draftRef.current[field] !== syncedRef.current[field];
      if (dirty || focusedRef.current === field || sending.current.has(field)) continue;
      waiting.current.delete(field);
      syncedRef.current = { ...syncedRef.current, [field]: value };
      next = { ...(next ?? draftRef.current), [field]: value };
    }
    if (next) {
      draftRef.current = next;
      setDraft(next);
    }
    // `state` changes when a save ends, which frees its fields.
  }, [remote.title, remote.body, focused, state]);

  // Save when the editor closes (route change) and when the page hides
  // (tab switch, app switch on a phone, tab close).
  useEffect(() => {
    mounted.current = true;
    const onHide = () => void flush();
    const onVisibility = () => {
      if (document.visibilityState === "hidden") void flush();
    };
    window.addEventListener("pagehide", onHide);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      window.removeEventListener("pagehide", onHide);
      document.removeEventListener("visibilitychange", onVisibility);
      mounted.current = false;
      void flush();
    };
  }, [flush]);

  return { draft, state, change, focus, blur, flush, discard };
}
