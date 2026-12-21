/** A pulsing signal dot that marks live data. */
export function LiveDot() {
  return (
    <span className="relative flex size-2" aria-hidden="true">
      <span className="market-ping absolute inline-flex size-full rounded-full bg-signal" />
      <span className="relative inline-flex size-2 rounded-full bg-signal" />
    </span>
  );
}
