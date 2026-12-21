import { calendarDay, shortDay } from "@/lib/format";

/** A due date as "Dec 18". The stored day shows in every time zone. */
export function DueDate({ value }: { value: string | null | undefined }) {
  const day = calendarDay(value);
  if (!day) return null;
  return <time dateTime={day}>{shortDay(day)}</time>;
}
