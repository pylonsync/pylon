"use client";

import { useState } from "react";
import { CalendarIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Calendar } from "@/components/ui/calendar";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";

const FORMAT = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
  year: "numeric",
  timeZone: "UTC",
});

/**
 * A day in a popover calendar. The value is "YYYY-MM-DD", or "" for none.
 * The trigger `id` lets a `FieldLabel` name it.
 */
export function DatePicker({
  id,
  value,
  placeholder = "No date",
  onValueChange,
}: {
  id?: string;
  value: string;
  placeholder?: string;
  onValueChange: (value: string) => void;
}) {
  const [open, setOpen] = useState(false);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger
        render={
          <Button
            id={id}
            type="button"
            variant="outline"
            className="w-full justify-start font-normal data-[empty=true]:text-muted-foreground"
            data-empty={value === ""}
          />
        }
      >
        <CalendarIcon data-icon="inline-start" />
        {value ? FORMAT.format(new Date(`${value}T00:00:00Z`)) : placeholder}
      </PopoverTrigger>
      <PopoverContent className="w-auto p-0" align="start">
        <Calendar
          value={value || null}
          onValueChange={(next) => {
            onValueChange(typeof next === "string" ? next : "");
            setOpen(false);
          }}
        />
        {value ? (
          <div className="border-t p-2">
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="w-full"
              onClick={() => {
                onValueChange("");
                setOpen(false);
              }}
            >
              Clear the date
            </Button>
          </div>
        ) : null}
      </PopoverContent>
    </Popover>
  );
}
