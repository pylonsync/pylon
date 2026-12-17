/**
 * Checks for the `ttlSecs` of `ctx.files.signedUrl` and
 * `ctx.files.externalUrl`, before the op goes to the host.
 */

/** Longest `ctx.files.signedUrl` lifetime. Mirrors the host's cap. */
export const SIGNED_URL_MAX_TTL_SECS = 24 * 3600;
/** Longest `ctx.files.externalUrl` lifetime. Mirrors the host's cap. */
export const EXTERNAL_URL_MAX_TTL_SECS = 7 * 24 * 3600;

/**
 * A file URL's `ttlSecs`, checked before it goes to the host: the host
 * reads a whole number of seconds, and a frame it cannot read gets no
 * reply. Omitted stays omitted (the host's default). Longer than `max`
 * becomes `max`.
 */
export function fileUrlTtl(
  name: string,
  ttlSecs: number | undefined | null,
  max: number,
): number | undefined {
  if (ttlSecs === undefined || ttlSecs === null) return undefined;
  if (typeof ttlSecs !== "number" || !Number.isInteger(ttlSecs) || ttlSecs < 1) {
    const err = new Error(`${name}: ttlSecs must be a whole number of seconds, 1 or more`);
    (err as { code?: string }).code = "INVALID_ARGS";
    throw err;
  }
  return Math.min(ttlSecs, max);
}
