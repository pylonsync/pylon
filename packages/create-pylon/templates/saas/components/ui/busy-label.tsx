import * as React from "react";

/**
 * A button label that changes while an action runs ("Save" → "Saving…")
 * without changing the button's width. Both labels sit in one grid cell, so
 * the button is always as wide as the longer one; the other is hidden.
 */
function BusyLabel({
  busy,
  idle,
  pending,
}: {
  busy: boolean;
  idle: React.ReactNode;
  pending: React.ReactNode;
}) {
  return (
    <span className="inline-grid justify-items-center">
      <span className={"col-start-1 row-start-1 " + (busy ? "invisible" : "")} aria-hidden={busy}>
        {idle}
      </span>
      <span className={"col-start-1 row-start-1 " + (busy ? "" : "invisible")} aria-hidden={!busy}>
        {pending}
      </span>
    </span>
  );
}

export { BusyLabel };
