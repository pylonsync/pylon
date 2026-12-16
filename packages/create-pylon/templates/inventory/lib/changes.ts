/**
 * The fields of `draft` whose values differ from `opened`.
 *
 * An edit form keeps the values it opened with and saves only what the person
 * changed. Saving every field would write back the old value of a field that
 * a teammate changed while the form was open.
 */
export function changedFields<T extends object>(opened: T, draft: T): Partial<T> {
  const changes: Partial<T> = {};
  for (const key of Object.keys(draft) as Array<keyof T>) {
    if (draft[key] !== opened[key]) changes[key] = draft[key];
  }
  return changes;
}
