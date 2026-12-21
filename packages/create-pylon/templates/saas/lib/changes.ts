/**
 * The fields of `draft` that differ from `initial`, the values the form
 * opened with. An edit form sends only these, so a save does not write back
 * a value that someone else changed while the form was open.
 */
export function changedFields<T extends Record<string, unknown>>(initial: T, draft: T): Partial<T> {
  const out: Partial<T> = {};
  for (const key of Object.keys(draft) as (keyof T)[]) {
    if (draft[key] !== initial[key]) out[key] = draft[key];
  }
  return out;
}
