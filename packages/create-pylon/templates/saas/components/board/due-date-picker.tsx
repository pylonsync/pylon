"use client";

import { useState } from "react";
import { CalendarDays, X } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Calendar } from "@/components/ui/calendar";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { shortDay } from "@/lib/format";

/** A due date (`YYYY-MM-DD`, or "" for none) picked from a calendar. */
export function DueDatePicker({
  id,
  value,
  today,
  onChange,
}: {
  id?: string;
  value: string;
  today: string;
  onChange: (value: string) => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <div className="flex items-center gap-1">
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          render={
            <Button
              id={id}
              type="button"
              variant="outline"
              className="min-w-0 flex-1 justify-start font-normal data-[empty=true]:text-muted-foreground"
              data-empty={!value}
            />
          }
        >
          <CalendarDays data-icon="inline-start" />
          <span className="truncate">{value ? shortDay(value, today) : "No due date"}</span>
        </PopoverTrigger>
        <PopoverContent align="start" className="w-auto p-0">
          <Calendar
            value={value || null}
            defaultMonth={(value || today).slice(0, 7)}
            onValueChange={(next) => {
              onChange(typeof next === "string" ? next : "");
              setOpen(false);
            }}
          />
        </PopoverContent>
      </Popover>
      {value ? (
        <Button type="button" variant="ghost" size="icon" aria-label="Remove the due date" onClick={() => onChange("")}>
          <X />
        </Button>
      ) : null}
    </div>
  );
}
