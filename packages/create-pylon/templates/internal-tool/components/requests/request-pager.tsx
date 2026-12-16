import { ChevronLeft, ChevronRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import type { Page } from "@/lib/requests";

/** "16–25 of 25" and the previous and next page buttons. */
export function RequestPager({
  page,
  onPageChange,
}: {
  page: Omit<Page<unknown>, "rows">;
  onPageChange: (page: number) => void;
}) {
  if (page.total === 0) return null;
  return (
    <nav
      aria-label="Pages"
      className="flex h-11 shrink-0 items-center justify-between gap-3 border-t px-3 md:px-5"
    >
      <p className="tabular text-xs text-muted-foreground">
        {page.from}–{page.to} of {page.total}
      </p>
      <div className="flex items-center gap-1">
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Previous page"
          disabled={page.page <= 1}
          onClick={() => onPageChange(page.page - 1)}
        >
          <ChevronLeft />
        </Button>
        <span className="tabular px-1 text-xs text-muted-foreground">
          Page {page.page} of {page.pageCount}
        </span>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Next page"
          disabled={page.page >= page.pageCount}
          onClick={() => onPageChange(page.page + 1)}
        >
          <ChevronRight />
        </Button>
      </div>
    </nav>
  );
}
