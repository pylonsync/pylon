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
 * the trigger `id` lets a `FieldLabel` name it.
 */
export function OptionSelect<T extends string = string>({
  id,
  value,
  options,
  placeholder,
  onValueChange,
  size,
  className,
  "aria-label": ariaLabel,
}: {
  id?: string;
  value: T | "";
  options: Option<T>[];
  placeholder?: string;
  onValueChange: (value: T | "") => void;
  size?: "sm" | "default";
  className?: string;
  "aria-label"?: string;
}) {
  return (
    <Select<T>
      value={value === "" ? null : value}
      items={options}
      placeholder={placeholder}
      onValueChange={(next) => onValueChange((next ?? "") as T | "")}
    >
      <SelectTrigger id={id} size={size} aria-label={ariaLabel} className={cn("w-full", className)}>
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
}
