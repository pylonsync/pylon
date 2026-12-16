import { Search } from "lucide-react";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import { OptionSelect } from "@/components/option-select";
import { CATEGORIES, SORTS, type SortId } from "@/lib/requests";

const CATEGORY_OPTIONS = [
  { value: "all", label: "All categories" },
  ...CATEGORIES.map((c) => ({ value: c.id as string, label: c.label })),
];
const SORT_OPTIONS = SORTS.map((s) => ({ value: s.id, label: s.label }));

/** Search, the category filter, and the sort order of the request list. */
export function RequestToolbar({
  query,
  category,
  sort,
  onQueryChange,
  onCategoryChange,
  onSortChange,
}: {
  query: string;
  /** A category id, or "" for every category. */
  category: string;
  sort: SortId;
  onQueryChange: (query: string) => void;
  onCategoryChange: (category: string) => void;
  onSortChange: (sort: SortId) => void;
}) {
  return (
    <div className="flex shrink-0 flex-wrap items-center gap-2 border-b px-3 py-2 md:px-5">
      <InputGroup className="h-8 w-full sm:w-64">
        <InputGroupAddon>
          <Search />
        </InputGroupAddon>
        <InputGroupInput
          type="search"
          aria-label="Search requests"
          placeholder="Search requests"
          value={query}
          onChange={(event) => onQueryChange(event.target.value)}
        />
      </InputGroup>
      <OptionSelect
        size="sm"
        aria-label="Category"
        className="min-w-0 flex-1 sm:w-40 sm:flex-none"
        value={category || "all"}
        options={CATEGORY_OPTIONS}
        onValueChange={(next) => onCategoryChange(next === "all" ? "" : next)}
      />
      <OptionSelect
        size="sm"
        aria-label="Sort"
        className="min-w-0 flex-1 sm:w-40 sm:flex-none"
        value={sort}
        options={SORT_OPTIONS}
        onValueChange={(next) => next && onSortChange(next)}
      />
    </div>
  );
}
