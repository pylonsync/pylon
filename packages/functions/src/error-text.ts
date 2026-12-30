/**
 * What a caller may read about an error that a server function or a page
 * throws.
 *
 * An error with a `code` keeps its message: `ctx.error(...)`, an error the app
 * gives a code itself, and the checks of the SDK. The text of an error without
 * a code, of a failed database operation and of a failed system call names
 * tables, files and hosts. The caller gets a fixed text and a reference, and
 * the server log has the error under that reference.
 */

/** On an error that the host answered because its database work failed. */
const SERVER_FAULT = Symbol("pylon.serverFault");

/** The requests whose `*_FAILED` answers carry the text of the database. */
const STORE_REQUESTS = new Set([
  "db",
  "crdt_op",
  "schedule",
  "cancel_schedule",
  "workflow_op",
  "audit_op",
]);

/** The error for a request that the host refused. `type` is the request's. */
export function hostError(type: string, code: string, message: string): Error {
  const err = Object.assign(new Error(message), { code });
  if (/^(SQLITE|PG)_/.test(code) || (STORE_REQUESTS.has(type) && /_FAILED$/.test(code))) {
    Object.defineProperty(err, SERVER_FAULT, { value: true });
  }
  return err;
}

/** Whether `err` comes from the operating system, Bun, Node or SQLite. */
function isSystemError(err: any): boolean {
  if (typeof err.errno === "number" || typeof err.syscall === "string") return true;
  // Bun and Node set `code` on their own errors without making it enumerable.
  // An app that assigns a code makes it enumerable.
  return (
    typeof err.code === "string" &&
    err.code.startsWith("ERR_") &&
    !Object.prototype.propertyIsEnumerable.call(err, "code")
  );
}

/** Whether the caller may read the message of `err`. */
export function hasPublicMessage(err: any): boolean {
  return (
    typeof err === "object" &&
    err !== null &&
    typeof err.code === "string" &&
    err.code.length > 0 &&
    !err[SERVER_FAULT] &&
    !isSystemError(err)
  );
}

/**
 * The text for a caller of an error that has no public message. `reference` is
 * the id of the error in the server log.
 */
export function hiddenErrorText(err: any, reference: string): string {
  if (/UNIQUE constraint failed|duplicate key value/i.test(String(err?.message))) {
    return `A row with this value already exists. Reference: ${reference}`;
  }
  return `The server could not complete the request. Reference: ${reference}`;
}

/**
 * A short id for an error, the same for the same message and stack. It says
 * nothing about their content (FNV-1a, 8 hex characters).
 */
export function errorDigest(err: any): string {
  const s = `${err?.message ?? ""}\n${err?.stack ?? ""}`;
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(16).padStart(8, "0");
}
