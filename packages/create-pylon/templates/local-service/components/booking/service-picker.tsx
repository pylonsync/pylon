"use client";

import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { ServiceItem } from "@/lib/site.config";

/** One service from the price list. The pressed one is filled in ink. */
export function ServicePicker({
  services,
  value,
  onChange,
  disabled = false,
}: {
  services: ServiceItem[];
  value: string;
  onChange: (slug: string) => void;
  /** Locks the choice, for example while a booking request runs. */
  disabled?: boolean;
}) {
  return (
    <ToggleGroup
      aria-label="Service"
      variant="outline"
      deselectable={false}
      disabled={disabled}
      value={[value]}
      onValueChange={(next) => {
        if (next[0]) onChange(next[0]);
      }}
      className="flex-wrap"
    >
      {services.map((service) => (
        <ToggleGroupItem
          key={service.slug}
          value={service.slug}
          className="h-auto gap-1.5 border-ink/40 px-3.5 py-1.5 text-[13px] hover:border-ink hover:bg-transparent aria-pressed:border-ink aria-pressed:bg-ink aria-pressed:text-cream"
        >
          {service.name}
          <span className="font-normal opacity-60">
            {service.price} · {service.durationMin}m
          </span>
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  );
}
