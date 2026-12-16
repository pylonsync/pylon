import { useEffect, useRef, useState } from "react";

/**
 * A form's draft and the values it opened with. Both reset when the form
 * opens or `recordKey` (the edited record's id) changes, and at no other
 * time, so a live update to the props does not erase what was typed.
 */
export function useFormDraft<T>(open: boolean, recordKey: string | null, make: () => T) {
  const makeRef = useRef(make);
  makeRef.current = make;
  const [initial, setInitial] = useState(make);
  const [draft, setDraft] = useState(initial);

  useEffect(() => {
    if (!open) return;
    const next = makeRef.current();
    setInitial(next);
    setDraft(next);
  }, [open, recordKey]);

  return { initial, draft, setDraft };
}
