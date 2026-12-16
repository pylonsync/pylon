import type { Ref } from "react";
import { Search, X } from "lucide-react";
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupInput } from "@/components/ui/input-group";
import { Kbd } from "@/components/ui/kbd";
import { Skeleton } from "@/components/ui/skeleton";
import { NoMatch, NoNotes } from "@/components/empty-states";
import { NoteRow } from "@/components/note-row";
import { groupNotes, type NoteRow as Note } from "@/lib/notes";

interface NoteListProps {
  notes: Note[];
  /** The id of the open note, from the route. */
  selectedId: string | null;
  loading: boolean;
  /** The time that relative times count from. */
  now: Date;
  query: string;
  onQueryChange: (query: string) => void;
  onCreate: () => void;
  searchRef?: Ref<HTMLInputElement>;
}

/** The search field and the notes, in a Pinned group and a Notes group. */
export function NoteList({ notes, selectedId, loading, now, query, onQueryChange, onCreate, searchRef }: NoteListProps) {
  const { pinned, others } = groupNotes(notes, query);
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="px-3 pb-2">
        <InputGroup>
          <InputGroupAddon>
            <Search />
          </InputGroupAddon>
          <InputGroupInput
            ref={searchRef}
            type="search"
            value={query}
            onChange={(e) => onQueryChange(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Escape" && query) {
                e.preventDefault();
                onQueryChange("");
              }
            }}
            placeholder="Search"
            aria-label="Search notes"
            className="[&::-webkit-search-cancel-button]:hidden"
          />
          <InputGroupAddon align="inline-end">
            {query ? (
              <InputGroupButton size="icon-xs" aria-label="Clear the search" onClick={() => onQueryChange("")}>
                <X />
              </InputGroupButton>
            ) : (
              <Kbd className="hidden md:inline-flex">/</Kbd>
            )}
          </InputGroupAddon>
        </InputGroup>
      </div>
      <nav aria-label="Notes" className="min-h-0 flex-1 overflow-y-auto px-2 pb-3">
        {loading ? (
          <NoteListSkeleton />
        ) : notes.length === 0 ? (
          <NoNotes onCreate={onCreate} />
        ) : pinned.length + others.length === 0 ? (
          <NoMatch query={query} onClear={() => onQueryChange("")} />
        ) : (
          <>
            {pinned.length > 0 ? (
              <NoteGroup label="Pinned" notes={pinned} selectedId={selectedId} now={now} />
            ) : null}
            <NoteGroup label="Notes" notes={others} selectedId={selectedId} now={now} />
          </>
        )}
      </nav>
    </div>
  );
}

function NoteGroup({
  label,
  notes,
  selectedId,
  now,
}: {
  label: string;
  notes: Note[];
  selectedId: string | null;
  now: Date;
}) {
  if (notes.length === 0) return null;
  const id = `note-group-${label.toLowerCase()}`;
  return (
    <section aria-labelledby={id} className="pt-2 first:pt-0">
      <h2 id={id} className="px-3 pt-1 pb-1 text-xs font-medium text-muted-foreground">
        {label}
      </h2>
      <ul className="flex flex-col gap-px">
        {notes.map((note) => (
          <li key={note.id}>
            <NoteRow note={note} active={note.id === selectedId} now={now} />
          </li>
        ))}
      </ul>
    </section>
  );
}

/** Rows in the shape of the list, shown until the first sync. */
export function NoteListSkeleton() {
  return (
    <div aria-hidden="true" className="flex flex-col gap-1 px-1 pt-1">
      {[0.7, 0.5, 0.8, 0.6, 0.4].map((width, i) => (
        <div key={i} className="flex flex-col gap-1.5 px-2 py-2">
          <Skeleton className="h-3.5" style={{ width: `${width * 100}%` }} />
          <Skeleton className="h-3" style={{ width: `${(width + 0.15) * 100}%` }} />
        </div>
      ))}
    </div>
  );
}
