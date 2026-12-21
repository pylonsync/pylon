import { Monitor, Moon, Sun } from "lucide-react";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { Theme } from "@/lib/theme";

const OPTIONS: { value: Theme; label: string; Icon: typeof Sun }[] = [
  { value: "light", label: "Light theme", Icon: Sun },
  { value: "dark", label: "Dark theme", Icon: Moon },
  { value: "system", label: "System theme", Icon: Monitor },
];

/** Light, dark or the system setting. `theme` is null until the saved choice is read. */
export function ThemeToggle({ theme, onThemeChange }: { theme: Theme | null; onThemeChange: (theme: Theme) => void }) {
  return (
    <ToggleGroup
      aria-label="Theme"
      size="sm"
      spacing={0}
      deselectable={false}
      value={theme ? [theme] : []}
      onValueChange={(values) => {
        const next = OPTIONS.find((option) => option.value === values[0]);
        if (next) onThemeChange(next.value);
      }}
    >
      {OPTIONS.map(({ value, label, Icon }) => (
        <ToggleGroupItem key={value} value={value} aria-label={label} title={label} className="text-muted-foreground">
          <Icon />
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  );
}
