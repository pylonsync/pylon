/**
 * The arguments with every null value left out. Pylon accepts `null` for an
 * optional argument. The edit functions read a missing field as "no change",
 * so a null must mean the same thing, not a crash or a reset to zero.
 */
export function withoutNulls<T extends object>(args: T): { [K in keyof T]: Exclude<T[K], null> } {
  return Object.fromEntries(Object.entries(args).filter(([, value]) => value !== null)) as {
    [K in keyof T]: Exclude<T[K], null>;
  };
}
