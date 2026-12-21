import { Search } from "lucide-react";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import { cn } from "@/lib/utils";

/**
 * The listing search. A plain GET form to /, so it works before hydration.
 * The input starts again from `defaultValue` when the URL query changes.
 */
export function SearchForm({
  id,
  defaultValue,
  placeholder,
  className,
}: {
  id: string;
  defaultValue: string;
  placeholder: string;
  className?: string;
}) {
  return (
    <form method="get" action="/" role="search" className={className}>
      <label htmlFor={id} className="sr-only">
        Search listings
      </label>
      <InputGroup className={cn("h-10 rounded-full bg-card")}>
        <InputGroupAddon className="pl-3.5">
          <Search aria-hidden="true" strokeWidth={1.75} />
        </InputGroupAddon>
        <InputGroupInput
          key={defaultValue}
          id={id}
          name="q"
          type="search"
          autoComplete="off"
          defaultValue={defaultValue}
          placeholder={placeholder}
          className="text-[16px] md:text-sm"
        />
      </InputGroup>
    </form>
  );
}
