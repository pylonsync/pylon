/**
 * The hero line: "3 project slots open, Q4 2026", with a green dot that
 * pulses while the count is live. Before the count arrives it keeps the
 * line's height, so the hero does not move.
 */
export function SlotsLine({ openSlots, period, live }: { openSlots?: number; period: string; live?: boolean }) {
  if (openSlots === undefined) return <span aria-hidden="true" className="inline-block h-5 w-56" />;
  const bookedOut = openSlots <= 0;
  return (
    <span className="inline-flex items-center gap-2.5 text-[14px] text-muted-foreground" data-testid="slots-line">
      <span className="relative flex size-2">
        {live && !bookedOut ? (
          <span className="absolute inline-flex size-2 animate-ping rounded-full bg-green-500/60" />
        ) : null}
        <span className={"relative inline-flex size-2 rounded-full " + (bookedOut ? "bg-muted-foreground/50" : "bg-green-600")} />
      </span>
      {bookedOut ? (
        <span>Booked through {period}</span>
      ) : (
        <span>
          <span className="text-ink tabular-nums">{openSlots}</span> {openSlots === 1 ? "project slot" : "project slots"}{" "}
          open, {period}
        </span>
      )}
    </span>
  );
}
