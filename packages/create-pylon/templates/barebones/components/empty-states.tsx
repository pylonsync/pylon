import { Link } from "@pylonsync/react";
import { ArrowLeft, FileQuestion, NotebookPen, Plus, SearchX } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty";

/** The list when the user has no notes. */
export function NoNotes({ onCreate }: { onCreate: () => void }) {
  return (
    <Empty className="py-10">
      <EmptyHeader>
        <EmptyMedia variant="icon">
          <NotebookPen />
        </EmptyMedia>
        <EmptyTitle>No notes</EmptyTitle>
        <EmptyDescription>Your notes save as you type and sync to each open tab.</EmptyDescription>
      </EmptyHeader>
      <EmptyContent>
        <Button size="sm" onClick={onCreate}>
          <Plus />
          Create a note
        </Button>
      </EmptyContent>
    </Empty>
  );
}

/** The list when no note matches the search. */
export function NoMatch({ query, onClear }: { query: string; onClear: () => void }) {
  return (
    <Empty className="py-10">
      <EmptyHeader>
        <EmptyMedia variant="icon">
          <SearchX />
        </EmptyMedia>
        <EmptyDescription className="line-clamp-3 [overflow-wrap:anywhere]">
          No notes match “{query.trim()}”.
        </EmptyDescription>
      </EmptyHeader>
      <EmptyContent>
        <Button size="sm" variant="outline" onClick={onClear}>
          Clear
        </Button>
      </EmptyContent>
    </Empty>
  );
}

/** The editor pane when no note is open (wide screens only). */
export function NoNoteSelected({ onCreate }: { onCreate?: () => void }) {
  return (
    <Empty>
      <EmptyHeader>
        <EmptyMedia variant="icon">
          <NotebookPen />
        </EmptyMedia>
        <EmptyDescription>Select a note, or create one.</EmptyDescription>
      </EmptyHeader>
      <EmptyContent>
        <Button size="sm" variant="outline" onClick={onCreate} disabled={!onCreate}>
          <Plus />
          New note
        </Button>
      </EmptyContent>
    </Empty>
  );
}

/** The editor pane for a note id that does not exist, or a note that was deleted. */
export function NoteNotFound() {
  return (
    <Empty>
      <EmptyHeader>
        <EmptyMedia variant="icon">
          <FileQuestion />
        </EmptyMedia>
        <EmptyTitle>Note not found</EmptyTitle>
        <EmptyDescription>The note was deleted, or the link is not correct.</EmptyDescription>
      </EmptyHeader>
      <EmptyContent>
        <Button size="sm" variant="outline" render={<Link href="/" />}>
          <ArrowLeft />
          All notes
        </Button>
      </EmptyContent>
    </Empty>
  );
}
