"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import type { NoteText } from "@/lib/notes";

export type TextField = keyof NoteText;
const FIELDS: TextField[] = ["title", "body"];

/**
 * - `idle`: nothing was saved since the editor opened.
 * - `saving`: a save is in progress, or an edit waits for its save.
 * - `saved`: the server has the text.
 * - `queued`: the text is saved on this device and syncs when the connection comes back.
 * - `failed`: the last save failed. The next edit or blur tries again.
 */
export type SaveState = "idle" | "saving" | "saved" | "queued" | "failed";

/**
 * The result of the save of one field. `"saved"`: the server has it.
 * `{ queued }`: the write waits on this device; `queued` resolves when the
 * server applies it and rejects when the server refuses it.
 */
export type SaveResult = "saved" | { queued: Promise<void> };

interface Options {
  /** The note's text as the live query has it now. */
  remote: NoteText;
  /**
   * Saves one changed field (`patch` has one key). It must queue the write
   * before its first `await`, so the writes keep their order. Rejects when
   * the save fails.
   */
  onSave: (patch: Partial<NoteText>) => Promise<SaveResult>;
  /** Milliseconds after the last keystroke before a save. */
  delay?: number;
}

/**
 * Autosave for the note editor.
 *
 * `synced` holds, per field, the last value this editor sent or took from
 * the server. A field is dirty when the draft differs from it. A flush saves
 * each dirty field on its own, so the server can take one field and refuse
 * the other. It does not wait for an earlier save, so
 * a tab that closes during a save still queues the latest text. The sync
 * engine stores a queued write on the device in the same task and sends the
 * writes in the order they were made. The editor saves when the page hides,
 * so the text typed last is queued before the tab closes.
 *
 * A save that fails, also a queued one that the server refuses later, makes
 * its field dirty again, unless a later save sent the field.
 *
 * A remote change (another tab) is a new value in `remote` that this editor
 * did not send. It replaces a field only when the user is not in that field,
 * has no unsaved change in it, and no save of it is open. Otherwise it waits,
 * and applies when the user leaves the field. If the user saves the field
 * first, the user's text wins and the waiting change is dropped.
 */
export function useAutosave({ remote, onSave, delay = 400 }: Options) {
  const [draft, setDraft] = useState<NoteText>(remote);
  const [state, setState] = useState<SaveState>("idle");
  const [focused, setFocused] = useState<TextField | null>(null);
  // Counts the saves that ended, so the merge effect runs after each one.
  const [closed, setClosed] = useState(0);

  const draftRef = useRef<NoteText>(remote);
  const syncedRef = useRef<NoteText>({ ...remote });
  // The last `remote` values seen, and the fields with a remote change that
  // is not applied yet.
  const remoteRef = useRef<NoteText>({ ...remote });
  const waiting = useRef<Set<TextField>>(new Set());
  // Per field, the saves of it that are open (not applied by the server and
  // not refused). A rollback of a refused save can reach `remote` before the
  // save rejects; it must not replace the text.
  const open = useRef<Record<TextField, number>>({ title: 0, body: 0 });
  // Per field, the number of the latest save that sent it. A refused save
  // that is not the latest of a field leaves that field alone.
  const revision = useRef<Record<TextField, number>>({ title: 0, body: 0 });
  // Saves waiting for a first answer, and queued saves waiting for the server.
  const counts = useRef({ sending: 0, queued: 0 });
  // A save failed, and its text is not sent again yet.
  const failed = useRef(false);
  // The last answer of a save that worked.
  const last = useRef<"saved" | "queued" | null>(null);
  const focusedRef = useRef<TextField | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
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

  const report = useCallback(() => {
    if (!mounted.current) return;
    const { sending, queued } = counts.current;
    if (sending > 0) setState("saving");
    else if (failed.current) setState("failed");
    // An edit that waits for its save (the typing has not stopped yet).
    else if (Object.keys(dirtyPatch()).length > 0) setState("saving");
    else if (queued > 0) setState("queued");
    else setState(last.current ?? "idle");
  }, [dirtyPatch]);

  /** Saves `field` with `value`; the save's outcome touches only that field. */
  const saveField = useCallback(
    async (field: TextField, value: string): Promise<void> => {
      const before = syncedRef.current[field];
      // Mark the value as sent now: the optimistic write shows it in
      // `remote` before the server answers, and it must not count as a
      // remote change.
      syncedRef.current = { ...syncedRef.current, [field]: value };
      // The user's text replaces a remote change that waited.
      waiting.current.delete(field);
      open.current[field] += 1;
      revision.current[field] += 1;
      const mine = revision.current[field];
      failed.current = false;
      counts.current.sending += 1;
      report();

      const close = () => {
        open.current[field] -= 1;
        // The field is free: apply a remote change that waited for it.
        if (mounted.current) setClosed((n) => n + 1);
      };
      const refused = () => {
        // Make the field dirty again, so the next flush sends it. A later
        // save of the field keeps its value, also when it sent the same text.
        if (revision.current[field] === mine) {
          syncedRef.current = { ...syncedRef.current, [field]: before };
          failed.current = true;
        }
      };

      let result: SaveResult;
      try {
        result = await onSaveRef.current({ [field]: value });
      } catch {
        counts.current.sending -= 1;
        close();
        refused();
        report();
        return;
      }
      counts.current.sending -= 1;
      if (result === "saved") {
        close();
        last.current = "saved";
        report();
        return;
      }
      counts.current.queued += 1;
      last.current = "queued";
      report();
      result.queued.then(
        () => {
          counts.current.queued -= 1;
          close();
          last.current = "saved";
          report();
        },
        () => {
          counts.current.queued -= 1;
          close();
          refused();
          report();
        },
      );
    },
    [report],
  );

  const flush = useCallback(async (): Promise<void> => {
    if (timer.current) {
      clearTimeout(timer.current);
      timer.current = null;
    }
    if (discarded.current) return;
    const patch = dirtyPatch();
    const fields = FIELDS.filter((field) => field in patch);
    // An edit that went back to the saved text leaves nothing to send; the
    // status no longer waits for it.
    if (fields.length === 0) return report();
    // Each field starts its save (and queues its write) before the next.
    await Promise.all(fields.map((field) => saveField(field, patch[field]!)));
  }, [dirtyPatch, report, saveField]);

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
      if (dirty || focusedRef.current === field || open.current[field] > 0) continue;
      waiting.current.delete(field);
      syncedRef.current = { ...syncedRef.current, [field]: value };
      next = { ...(next ?? draftRef.current), [field]: value };
    }
    if (next) {
      draftRef.current = next;
      setDraft(next);
    }
    // `closed` changes when a save ends, which frees its fields.
  }, [remote.title, remote.body, focused, closed]);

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
