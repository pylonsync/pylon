import { X } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { cn } from "@/lib/utils";

export interface Option<T extends string = string> {
  value: T;
  label: string;
}

/**
 * One choice from a short list. An empty `value` shows the placeholder, and
 * the trigger `id` lets a `FieldLabel` name it. With `clearLabel`, a button
 * beside the trigger sets the value back to empty, for an optional field.
 * `className` sets the width and placement of the whole control, and
 * `triggerClassName` styles the trigger only, such as its background.
 */
export function OptionSelect<T extends string = string>({
  id,
  value,
  options,
  placeholder,
  onValueChange,
  size,
  className,
  triggerClassName,
  disabled,
  clearLabel,
  "aria-label": ariaLabel,
}: {
  id?: string;
  value: T | "";
  options: Option<T>[];
  placeholder?: string;
  onValueChange: (value: T | "") => void;
  size?: "sm" | "default";
  className?: string;
  triggerClassName?: string;
  /** Blocks the select and its clear button. */
  disabled?: boolean;
  /** The clear button's label, such as "Clear company". */
  clearLabel?: string;
  "aria-label"?: string;
}) {
  const select = (
    <Select<T>
      value={value === "" ? null : value}
      items={options}
      placeholder={placeholder}
      disabled={disabled}
      onValueChange={(next) => onValueChange((next ?? "") as T | "")}
    >
      <SelectTrigger
        id={id}
        size={size}
        aria-label={ariaLabel}
        className={cn("w-full", !clearLabel && className, triggerClassName)}
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {options.map((option) => (
          <SelectItem key={option.value} value={option.value}>
            {option.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
  if (!clearLabel) return select;
  return (
    <div className={cn("flex items-center gap-1", className)}>
      <div className="min-w-0 flex-1">{select}</div>
      {value !== "" ? (
        <Button
          type="button"
          variant="ghost"
          size={size === "sm" ? "icon-sm" : "icon"}
          aria-label={clearLabel}
          disabled={disabled}
          onClick={() => onValueChange("")}
        >
          <X />
        </Button>
      ) : null}
    </div>
  );
}
