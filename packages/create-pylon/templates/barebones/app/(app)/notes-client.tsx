"use client";

import { createContext, useCallback, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { callFn, db, useOutbox, useRouter, useSyncStatus } from "@pylonsync/react";
import { EnsureGuest } from "@pylonsync/client";
import { toast } from "@/components/ui/toast";
import { NoNoteSelected, NoteNotFound } from "@/components/empty-states";
import { NoteEditor, NoteEditorSkeleton } from "@/components/note-editor";
import { NoteList, NoteListSkeleton } from "@/components/note-list";
import { NotesShell } from "@/components/notes-shell";
import { SyncStatus } from "@/components/sync-status";
import { ThemeToggle } from "@/components/theme-toggle";
import { APP_NAME } from "@/lib/app";
import { useNow, useOnline } from "@/lib/browser";
import type { NoteRow, NoteText } from "@/lib/notes";
import { useOpenWhenLoaded } from "@/lib/open-when-loaded";
import {
  ArrivalOrder,
  byNote,
  findQueuedUpdate,
  recordLaterWrite,
  replacedFailures,
  replacedStore,
} from "@/lib/outbox";
import { isEditable, shortcutFor } from "@/lib/shortcuts";
import { reportFailure } from "@/lib/report-failure";
import { useTheme } from "@/lib/theme";
import type { SaveResult } from "@/lib/use-autosave";
import { createWelcomeOnce } from "@/lib/welcome";

// The client islands. This file is the only one that touches `db`: the
// components in components/ take props.
//
// `NotesApp` wraps every page in app/(app). It lives in the layout, so the
// list keeps its state (search, scroll) when the open note changes. The
// pages render `StartPane` or `NotePane`, which read the notes and the
// actions from `NotesContext`.

interface NotesApi {
  notes: NoteRow[];
  loading: boolean;
  /** True once the server confirmed the list in this session. */
  synced: boolean;
  online: boolean;
  now: Date;
  /** A note that is being deleted from this tab. Its pane shows nothing while the route changes. */
  leavingId: string | null;
  create: () => void;
  save: (id: string, patch: Partial<NoteText>) => Promise<SaveResult>;
  setPinned: (id: string, pinned: boolean) => void;
  duplicate: (id: string, text: NoteText) => Promise<void>;
  remove: (note: NoteRow, text: NoteText) => void;
}

const NotesContext = createContext<NotesApi | null>(null);

/**
 * `<EnsureGuest>` makes a guest session on the first visit (POST
 * /api/auth/guest), so the app works with no sign-in. Each browser is its own
 * user, and the policy in app.ts keeps the notes private.
 */
export function NotesApp({ selectedId, children }: { selectedId: string | null; children: ReactNode }) {
  return (
    <EnsureGuest
      fallback={
        <NotesShell
          appName={APP_NAME}
          noteOpen={selectedId !== null}
          list={
            <div className="flex-1 px-2">
              <NoteListSkeleton />
            </div>
          }
          footer={null}
        >
          {children}
        </NotesShell>
      }
    >
      <LiveNotes selectedId={selectedId}>{children}</LiveNotes>
    </EnsureGuest>
  );
}

function isQueued(rowId: string, kind: string): boolean {
  return db.sync.outbox().pending.some((write) => write.rowId === rowId && write.kind === kind);
}

function LiveNotes({ selectedId, children }: { selectedId: string | null; children: ReactNode }) {
  // A live query: it re-renders when a note changes here or in another tab.
  const { data, loading, synced } = db.useQuery<NoteRow>("Note");
  const notes = data ?? [];
  const notesRef = useRef(notes);
  notesRef.current = notes;

  const router = useRouter();
  const status = useSyncStatus();
  const outbox = useOutbox();
  const online = useOnline();
  const now = useNow();
  const [theme, setTheme] = useTheme();
  const [query, setQuery] = useState("");
  const [leavingId, setLeavingId] = useState<string | null>(null);
  const searchRef = useRef<HTMLInputElement>(null);
  const creating = useRef(false);

  const create = useCallback(async () => {
    if (creating.current) return;
    creating.current = true;
    try {
      // db.insert is optimistic: the row shows at once. No userId is sent:
      // `field.owner()` stamps it on the server.
      const id = await reportFailure("The note was not created", () =>
        db.insert("Note", { title: "", body: "", pinned: false, updatedAt: new Date().toISOString() }),
      );
      setQuery("");
      router.push(`/notes/${id}`);
    } catch {
      // reportFailure showed the error.
    } finally {
      creating.current = false;
    }
  }, [router]);

  // Queued writes that a save waits for: each settles when the write
  // leaves the outbox, applied or refused (see the effect below).
  const watched = useRef(new Map<string, { resolve: () => void; reject: (err: Error) => void }>());
  // Per write, the fields that later writes of the same note set (see
  // `Replaced` in lib/outbox.ts). Kept in localStorage, so it holds after a
  // reload and in every tab.
  const replaced = useMemo(() => replacedStore(typeof localStorage === "undefined" ? null : localStorage), []);
  const arrivals = useRef(new ArrivalOrder());
  const settleOutbox = useCallback(() => {
    const box = db.sync.outbox();
    for (const [opId, watcher] of watched.current) {
      const refused = box.failed.find((write) => write.id === opId);
      if (refused) watcher.reject(new Error(refused.error ?? "The server refused the change."));
      else if (!box.pending.some((write) => write.id === opId)) watcher.resolve();
      else continue;
      watched.current.delete(opId);
    }
    // Writes from other tabs: a write that arrives after another write of
    // the same note is later than it.
    const record = replaced.update((r) => arrivals.current.observe([...box.pending, ...box.failed], r));
    // A later write replaces these failures, so their Retry cannot put older
    // text back. When the later write is refused too, only it stays.
    for (const opId of replacedFailures(box.failed, record)) db.sync.dismissWrite(opId);
  }, [replaced]);
  useEffect(settleOutbox, [outbox, settleOutbox]);

  /**
   * Starts `run`, which must queue its write to note `id` before its first
   * await, and records that the write replaces `fields` of the earlier
   * writes of the note. The earlier writes are the ones in the outbox before
   * `run` starts, so the order needs no clock.
   */
  const replacing = useCallback(
    <T,>(id: string, fields: string[], run: () => Promise<T>): Promise<T> => {
      const box = db.sync.outbox();
      const earlier = byNote([...box.pending, ...box.failed]).get(id) ?? [];
      const done = run();
      replaced.update((record) => recordLaterWrite(record, earlier, fields));
      settleOutbox();
      return done;
    },
    [replaced, settleOutbox],
  );

  const save = useCallback(
    async (id: string, patch: Partial<NoteText>): Promise<SaveResult> => {
      return reportFailure("The note was not saved", async () => {
        if (!notesRef.current.some((note) => note.id === id)) throw new Error("The note was deleted.");
        // The editor saves one field at a time (lib/use-autosave.ts). Only
        // that field goes to the server, so a save from this tab does not
        // overwrite a field that another tab changed, and a refusal of one
        // field leaves the other alone. db.update queues the write before
        // its first await, so saves keep their order.
        const [field] = Object.keys(patch);
        const stamp = new Date().toISOString();
        await replacing(id, [field], () => db.update("Note", id, { ...patch, updatedAt: stamp }));
        // Offline, db.update resolves once the write is queued on this
        // device. The save then waits for the server's answer.
        const queued = findQueuedUpdate(db.sync.outbox().pending, id, field, stamp);
        if (!queued) return "saved";
        const settled = new Promise<void>((resolve, reject) => {
          watched.current.set(queued.id, { resolve, reject });
        });
        settleOutbox();
        // A queued write that the server refuses shows in the sync status.
        settled.catch(() => {});
        return { queued: settled };
      });
    },
    [replacing, settleOutbox],
  );

  const setPinned = useCallback(
    (id: string, pinned: boolean) => {
      void reportFailure(pinned ? "The note was not pinned" : "The note was not unpinned", () =>
        replacing(id, ["pinned"], () => db.update("Note", id, { pinned })),
      ).catch(() => {});
    },
    [replacing],
  );

  const openNote = useCallback((id: string) => router.push(`/notes/${id}`), [router]);
  const openWhenLoaded = useOpenWhenLoaded({
    ids: notes.map((note) => note.id),
    currentId: selectedId,
    navigate: openNote,
  });

  const duplicate = useCallback(
    async (id: string, text: NoteText) => {
      const open = openWhenLoaded();
      // A server function: it reads the note with the caller's access and
      // inserts the copy with the text on screen. See functions/duplicateNote.ts.
      const copy = await reportFailure("The note was not duplicated", () =>
        callFn<{ id: string }>("duplicateNote", { id, title: text.title, body: text.body }),
      );
      setQuery("");
      open(copy.id);
    },
    [openWhenLoaded],
  );

  const restore = useCallback(
    async (note: NoteRow, text: NoteText) => {
      const edited = text.title !== note.title || text.body !== note.body;
      const id = await reportFailure("The note was not restored", () =>
        db.insert("Note", {
          title: text.title,
          body: text.body,
          pinned: note.pinned,
          ...(note.createdAt ? { createdAt: note.createdAt } : {}),
          updatedAt: edited || !note.updatedAt ? new Date().toISOString() : note.updatedAt,
        }),
      );
      setQuery("");
      router.push(`/notes/${id}`);
    },
    [router],
  );

  const remove = useCallback(
    (note: NoteRow, text: NoteText) => {
      setLeavingId(note.id);
      router.push("/");
      // The kit wraps a long title and limits the toast to 4 lines.
      const name = text.title.trim() || "Untitled";
      reportFailure("The note was not deleted", () => db.delete("Note", note.id))
        .then(() => {
          toast("The note was deleted", {
            description: isQueued(note.id, "delete")
              ? `“${name}” is deleted on this device. The delete syncs when the connection comes back.`
              : `“${name}”`,
            // Undo makes a new note with the same text. The new note has a
            // new id, so a tab that has the old link open shows "Note not found".
            action: { label: "Undo", onAction: () => restore(note, text) },
          });
        })
        .catch(() => setLeavingId(null));
    },
    [restore, router],
  );

  // Forget the deleted note once the route has moved away from it.
  useEffect(() => {
    if (leavingId && selectedId !== leavingId) setLeavingId(null);
  }, [leavingId, selectedId]);

  // Both pages render in the browser (`navigation = "client"`). Load their
  // code now, so a note opens also after the connection is gone.
  useEffect(() => {
    router.prefetch("/");
    router.prefetch("/notes/new");
  }, [router]);

  // The welcome note, once per browser, when a new user has no notes.
  const empty = synced && !loading && notes.length === 0;
  useEffect(() => {
    if (!empty) return;
    void createWelcomeOnce({
      storage: window.localStorage,
      create: (note) => db.insert("Note", { ...note, updatedAt: new Date().toISOString() }),
    }).catch(() => {});
  }, [empty]);

  // Alt+N makes a note. "/" moves to the search field.
  const createRef = useRef(create);
  createRef.current = create;
  useEffect(() => {
    function onKeyDown(e: KeyboardEvent) {
      const shortcut = shortcutFor({
        key: e.key,
        code: e.code,
        altKey: e.altKey,
        shiftKey: e.shiftKey,
        metaKey: e.metaKey,
        ctrlKey: e.ctrlKey,
        isComposing: e.isComposing,
        defaultPrevented: e.defaultPrevented,
        editable: isEditable(e.target),
      });
      if (shortcut === "new-note") {
        e.preventDefault();
        void createRef.current();
        return;
      }
      if (shortcut !== "search") return;
      const search = searchRef.current;
      // On a phone with a note open, the list is hidden.
      if (!search || search.offsetParent === null) return;
      e.preventDefault();
      search.focus();
    }
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const api = useMemo<NotesApi>(
    () => ({
      notes,
      loading,
      synced,
      online,
      now,
      leavingId,
      create: () => void create(),
      save,
      setPinned,
      duplicate,
      remove,
    }),
    [notes, loading, synced, online, now, leavingId, create, save, setPinned, duplicate, remove],
  );

  return (
    <NotesContext.Provider value={api}>
      <NotesShell
        appName={APP_NAME}
        noteOpen={selectedId !== null}
        onCreate={api.create}
        list={
          <NoteList
            notes={notes}
            selectedId={selectedId}
            loading={loading}
            now={now}
            query={query}
            onQueryChange={setQuery}
            onCreate={api.create}
            searchRef={searchRef}
          />
        }
        footer={
          <>
            <SyncStatus
              status={status}
              online={online}
              pending={outbox.pending}
              failed={outbox.failed}
              notes={notes}
              // A retry the server refuses again goes back to the failed list.
              onRetry={(id) => void outbox.retry(id).catch(() => {})}
              onDismiss={outbox.dismiss}
            />
            <ThemeToggle theme={theme} onThemeChange={setTheme} />
          </>
        }
      >
        {children}
      </NotesShell>
    </NotesContext.Provider>
  );
}

/** The pane at `/`: no note is open. */
export function StartPane() {
  const api = useContext(NotesContext);
  return (
    <div className="flex h-full items-center justify-center p-6">
      <NoNoteSelected onCreate={api?.create} />
    </div>
  );
}

/** The pane at `/notes/[id]`. */
export function NotePane({ id }: { id: string }) {
  const api = useContext(NotesContext);
  if (!api || api.leavingId === id) return api ? null : <NoteEditorSkeleton />;
  const note = api.notes.find((n) => n.id === id);
  if (!note) {
    // Before the first sync the note can still be on its way. Offline, the
    // local copy is all there is.
    if (api.synced || (!api.loading && !api.online)) {
      return (
        <div className="flex h-full items-center justify-center p-6">
          <NoteNotFound />
        </div>
      );
    }
    return <NoteEditorSkeleton />;
  }
  return (
    <NoteEditor
      key={note.id}
      note={note}
      now={api.now}
      onSave={(patch) => api.save(note.id, patch)}
      onPinnedChange={(pinned) => api.setPinned(note.id, pinned)}
      onDuplicate={(text) => api.duplicate(note.id, text)}
      onDelete={(text) => api.remove(note, text)}
    />
  );
}
