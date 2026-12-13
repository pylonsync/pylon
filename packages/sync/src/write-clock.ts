/**
 * Times for local writes, in ms since the epoch. `next()` is never
 * earlier than a time this clock gave out or saw, so writes keep the
 * order they were made in when the system clock moves back. Writes with
 * equal times apply in the order they were first applied. The engine
 * gives one clock to its store and its mutation queue, so queued writes
 * and writes outside the queue share one order; pass one clock to both
 * when using them without the engine.
 */
export class WriteClock {
  private last = 0;

  next(): number {
    this.last = Math.max(Date.now(), this.last);
    return this.last;
  }

  /** A time made elsewhere (a stored or forwarded write): later times
   *  come after it. */
  observe(at: number): void {
    if (at > this.last) this.last = at;
  }
}
