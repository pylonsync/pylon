"use client";

import * as React from "react";
import { CalendarIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Calendar } from "@/components/ui/calendar";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Example, Showcase } from "../showcase";

/** Date pickers: inline, as a range, and in a popover. */
export function CalendarShowcase() {
  return (
    <Showcase
      id="calendar"
      title="Calendar"
      source="components/ui/calendar.tsx"
      description="Use a calendar to pick a date or a range. Show it in a popover next to a form field."
    >
      <Example label="One date">
        <Calendar defaultValue="2026-12-16" className="rounded-lg border" />
      </Example>
      <Example label="Range, with month and year menus">
        <Calendar
          mode="range"
          defaultValue={["2026-12-08", "2026-12-12"]}
          captionLayout="dropdown"
          className="rounded-lg border"
        />
      </Example>
      <Example label="In a popover">
        <DatePicker />
      </Example>
    </Showcase>
  );
}

const DATE_FORMAT = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
  year: "numeric",
  timeZone: "UTC",
});

function DatePicker() {
  const [date, setDate] = React.useState<string | null>(null);
  const [open, setOpen] = React.useState(false);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger render={<Button variant="outline" className="w-48 justify-start" />}>
        <CalendarIcon data-icon="inline-start" />
        {date ? DATE_FORMAT.format(new Date(date)) : "Pick a due date"}
      </PopoverTrigger>
      <PopoverContent className="w-auto p-0" align="start">
        <Calendar
          value={date}
          onValueChange={(value) => {
            setDate(typeof value === "string" ? value : null);
            setOpen(false);
          }}
        />
      </PopoverContent>
    </Popover>
  );
}
