/**
 * Times for local writes, in ms since the epoch. Each `next()` is later
 * than every time this clock gave out or saw, so writes keep the order
 * they were made in when the system clock moves back. The engine gives
 * one clock to its store and its mutation queue: queued writes and
 * writes outside the queue then share one order.
 */
export class WriteClock {
  private last = 0;

  next(): number {
    // 1 µs apart: distinct at current epoch-ms magnitudes.
    this.last = Math.max(Date.now(), this.last + 0.001);
    return this.last;
  }

  /** A time made elsewhere (a stored or forwarded write): later times
   *  come after it. */
  observe(at: number): void {
    if (at > this.last) this.last = at;
  }
}
