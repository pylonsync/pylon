import { Progress } from "@/components/ui/progress";
import { cn } from "@/lib/utils";
import { shortDay } from "@/lib/format";
import { initials } from "@/lib/names";
import { daysUntil, PRIORITY_LABEL, STATUS_LABEL, type TaskPriority, type TaskStatus } from "@/lib/tasks";

// Small presentational pieces shared by the Overview, the project list, and
// the task board. No data access here: every component renders from props.

/** Status glyph: an outlined circle that fills as the task moves to done. */
export function StatusIcon({ status, className = "size-3.5" }: { status: string; className?: string }) {
  const s = status as TaskStatus;
  const label = STATUS_LABEL[s] ?? status;
  if (s === "done") {
    return (
      <svg viewBox="0 0 14 14" className={cn("shrink-0 text-brand", className)} role="img" aria-label={label}>
        <circle cx="7" cy="7" r="6.25" fill="currentColor" stroke="currentColor" strokeWidth="1.5" />
        <path d="M4.3 7.2 6.1 9l3.6-3.8" fill="none" stroke="white" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round" />
      </svg>
    );
  }
  const tone =
    s === "in_progress" ? "text-amber-500" : s === "in_review" ? "text-emerald-500" : "text-muted-foreground/70";
  // The share of the inner disc that is filled: 0 for to do, half for in
  // progress, three quarters for in review.
  const fill = s === "in_progress" ? 0.5 : s === "in_review" ? 0.75 : 0;
  const r = 3.25;
  const c = 2 * Math.PI * r;
  return (
    <svg viewBox="0 0 14 14" className={cn("shrink-0", tone, className)} role="img" aria-label={label}>
      <circle cx="7" cy="7" r="6.25" fill="none" stroke="currentColor" strokeWidth="1.5" />
      {fill > 0 ? (
        <circle
          cx="7"
          cy="7"
          r={r}
          fill="none"
          stroke="currentColor"
          strokeWidth={r * 2}
          strokeDasharray={`${c * fill} ${c}`}
          transform="rotate(-90 7 7)"
        />
      ) : null}
    </svg>
  );
}

/** Priority glyph: three bars for high/medium/low, a filled square for urgent. */
export function PriorityIcon({
  priority,
  className = "size-3.5",
}: {
  priority?: string | null;
  className?: string;
}) {
  const p = (priority ?? "none") as TaskPriority;
  const label = `Priority: ${PRIORITY_LABEL[p] ?? p}`;
  if (p === "urgent") {
    return (
      <svg viewBox="0 0 14 14" className={cn("shrink-0 text-orange-500", className)} role="img" aria-label={label}>
        <rect x="1" y="1" width="12" height="12" rx="3" fill="currentColor" />
        <path d="M7 3.8v4" stroke="white" strokeWidth="1.6" strokeLinecap="round" />
        <circle cx="7" cy="10.1" r="0.95" fill="white" />
      </svg>
    );
  }
  if (p === "none") {
    return (
      <svg viewBox="0 0 14 14" className={cn("shrink-0 text-muted-foreground/50", className)} role="img" aria-label={label}>
        <path d="M2.5 7h2M6 7h2M9.5 7h2" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
      </svg>
    );
  }
  const level = p === "high" ? 3 : p === "medium" ? 2 : 1;
  return (
    <svg viewBox="0 0 14 14" className={cn("shrink-0 text-foreground/70", className)} role="img" aria-label={label}>
      {[0, 1, 2].map((i) => (
        <rect
          key={i}
          x={2 + i * 3.75}
          y={9.5 - i * 3}
          width="2.5"
          height={2.5 + i * 3}
          rx="0.75"
          fill="currentColor"
          opacity={i < level ? 1 : 0.22}
        />
      ))}
    </svg>
  );
}

/**
 * Due date with its urgency: red when overdue, amber when due today or
 * tomorrow. `today` comes from the server render so the SSR HTML and the
 * hydrated client agree.
 */
export function DueLabel({ due, today, done }: { due?: string | null; today: string; done?: boolean }) {
  if (!due) return null;
  const days = daysUntil(due, today);
  const tone = done
    ? "text-muted-foreground/70"
    : days < 0
      ? "text-destructive"
      : days <= 1
        ? "text-amber-600"
        : "text-muted-foreground";
  const label = done ? shortDay(due, today) : days === 0 ? "Today" : days === 1 ? "Tomorrow" : shortDay(due, today);
  return (
    <span className={cn("whitespace-nowrap text-xs tabular-nums", tone)}>
      <span className="sr-only">{days < 0 && !done ? "Overdue, due " : "Due "}</span>
      {label}
    </span>
  );
}

/** A progress bar with the percentage beside it. */
export function TaskProgress({ percent, className }: { percent: number; className?: string }) {
  return (
    <div className={cn("flex items-center gap-2.5", className)}>
      <Progress value={percent} aria-label="Tasks done" className="flex-1 *:data-[slot=progress-track]:h-1.5 [&_[data-slot=progress-track]>*]:bg-brand" />
      <span className="w-9 text-right font-mono text-xs tabular-nums text-muted-foreground">{percent}%</span>
    </div>
  );
}

/** A project's monogram on a neutral tile. */
export function ProjectMark({ name, className }: { name: string; className?: string }) {
  return (
    <span
      aria-hidden="true"
      className={cn(
        "inline-flex size-7 shrink-0 items-center justify-center rounded-md bg-muted text-[11px] font-semibold text-muted-foreground ring-1 ring-foreground/5 ring-inset",
        className,
      )}
    >
      {initials(name)}
    </span>
  );
}
