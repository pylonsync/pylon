import type { ReactNode } from "react";
import { Plus } from "lucide-react";
import { cn } from "cn";
import { Button } from "@/components/ui/button";
import { Kbd, KbdGroup } from "@/components/ui/kbd";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";

interface NotesShellProps {
  appName: string;
  /** True on /notes/[id]. A phone then shows the editor and hides the list. */
  noteOpen: boolean;
  onCreate?: () => void;
  /** The search and the notes. */
  list: ReactNode;
  /** The sync status and the theme toggle. */
  footer: ReactNode;
  /** The editor pane: the page. */
  children: ReactNode;
}

/**
 * The two-column frame: the list on the left, the editor pane on the right.
 * Under the `md` breakpoint one column shows at a time.
 */
export function NotesShell({ appName, noteOpen, onCreate, list, footer, children }: NotesShellProps) {
  return (
    <div className="flex h-dvh w-full overflow-hidden">
      <aside
        aria-label="Notes"
        className={cn(
          "w-full shrink-0 flex-col border-r bg-sidebar text-sidebar-foreground md:flex md:w-72 lg:w-80",
          noteOpen ? "hidden" : "flex",
        )}
      >
        <header className="flex h-12 shrink-0 items-center gap-2 pr-2 pl-4">
          <h1 className="min-w-0 flex-1 truncate text-sm font-semibold">{appName}</h1>
          <Tooltip>
            <TooltipTrigger
              render={
                // aria-disabled, not disabled: a disabled button gets no
                // focus, so its tooltip never shows to keyboard users.
                <Button
                  variant="ghost"
                  size="icon"
                  aria-label="New note"
                  aria-disabled={onCreate ? undefined : true}
                  onClick={onCreate}
                />
              }
            >
              <Plus />
            </TooltipTrigger>
            <TooltipContent>
              New note
              <KbdGroup>
                <Kbd>Alt</Kbd>
                <Kbd>N</Kbd>
              </KbdGroup>
            </TooltipContent>
          </Tooltip>
        </header>
        {list}
        <footer className="flex h-11 shrink-0 items-center justify-between gap-2 border-t pr-2 pl-4">{footer}</footer>
      </aside>
      <main className={cn("min-w-0 flex-1 overflow-y-auto bg-background md:block", noteOpen ? "block" : "hidden")}>
        {children}
      </main>
    </div>
  );
}
