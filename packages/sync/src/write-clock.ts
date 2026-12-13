/**
 * Times for local writes, in ms since the epoch. Never earlier than a
 * time this clock gave out or saw, so writes keep the order they were
 * made in when the system clock moves back. The engine gives one clock
 * to its store and its mutation queue, so queued writes and writes
 * outside the queue share one order; pass one clock to both when using
 * them without the engine.
 */
export class WriteClock {
  private last = 0;

  /** A queue time: later than every time this clock gave out or saw, so
   *  a stored queue keeps its order when read again. 1 µs apart, distinct
   *  at current epoch-ms magnitudes. */
  next(): number {
    this.last = Math.max(Date.now(), this.last + 0.001);
    return this.last;
  }

  /** A time for a write outside the queue: no earlier than any time this
   *  clock gave out or saw. The store orders equal times by when each
   *  write was first applied. */
  now(): number {
    this.last = Math.max(Date.now(), this.last);
    return this.last;
  }

  /** A time made elsewhere (a stored or forwarded write): later times
   *  come after it. */
  observe(at: number): void {
    if (at > this.last) this.last = at;
  }
}
