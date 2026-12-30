// File upload: POST /api/files/init, PUT the bytes, POST /api/files/confirm.
//
// `@pylonsync/react`'s `uploadFile` and the sync engine's offline upload
// queue both call `uploadBytes`, so the two never send a file differently.

import {
  pylonFetch,
  pylonFetchRaw,
  PylonHttpError,
  withTimeoutSignal,
  type TransportConfig,
} from "./transport";

/** Default timeout for the raw byte PUT during file uploads (ms). */
const DEFAULT_UPLOAD_PUT_TIMEOUT_MS = 120_000;

export interface UploadedFile {
  id: string;
  /** Where to read the file. Store this on your row. */
  url: string;
  size: number;
}

/**
 * Who can read an uploaded file through `url`.
 *   - "private" (default): only the uploader.
 *   - "public": anyone, signed in or not. Use it for content every visitor
 *     sees, such as feed photos or listing images.
 * Writes and deletes stay with the uploader either way. On a CDN-backed
 * store (Stack0, a public bucket) every file is served by its URL, so the
 * setting only changes reads that go through `/api/files/<id>`.
 */
export type FileVisibility = "private" | "public";

export interface UploadBytesOptions {
  filename?: string;
  contentType?: string;
  visibility?: FileVisibility;
  /** Timeout (ms) for the byte PUT request. Defaults to 120_000ms so a
   *  stalled mobile upload cannot wedge UploadQueue indefinitely. */
  timeoutMs?: number;
  /** The user the upload belongs to (`null` = anonymous). When the server
   *  resolves the request to another user it stores nothing and answers
   *  409 `SESSION_CHANGED`. Without it no check is made. */
  expectedUser?: string | null;
  /** The organization the upload is made in (`null` = none), checked in the
   *  same way. */
  expectedTenant?: string | null;
}

/**
 * Upload a file (File, Blob, or raw bytes) in three steps:
 *   1. POST /api/files/init with the name, type, size, and visibility;
 *   2. PUT the bytes to the returned upload URL;
 *   3. POST /api/files/confirm, which returns `{ id, url, size }`.
 *
 * The upload URL is either pylon's own receiver (local disk), which needs
 * the session like any API call, or a presigned storage URL, whose
 * signature is the credential. The session is never sent to a presigned
 * URL on another origin.
 *
 * Throws `PylonHttpError` (with `status`) when the server answers with an
 * error, and the fetch error when there is no network.
 */
export async function uploadBytes(
  transport: TransportConfig,
  input: File | Blob | ArrayBuffer | Uint8Array,
  options: UploadBytesOptions = {},
): Promise<UploadedFile> {
  let body: BodyInit;
  let size: number;
  let filename = options.filename;
  let contentType = options.contentType;

  if (typeof File !== "undefined" && input instanceof File) {
    body = input;
    size = input.size;
    filename ??= input.name;
    contentType ??= input.type || "application/octet-stream";
  } else if (typeof Blob !== "undefined" && input instanceof Blob) {
    body = input;
    size = input.size;
    contentType ??= input.type || "application/octet-stream";
  } else if (input instanceof ArrayBuffer) {
    body = input;
    size = input.byteLength;
  } else {
    // Newer TS lib types refuse `Uint8Array<ArrayBufferLike>` as BodyInit
    // directly even though every runtime accepts it. Hand fetch the
    // underlying ArrayBuffer slice to sidestep the type narrowing.
    const u8 = input as Uint8Array;
    body = u8.buffer.slice(u8.byteOffset, u8.byteOffset + u8.byteLength) as ArrayBuffer;
    size = u8.byteLength;
  }

  filename ??= "upload";
  contentType ??= "application/octet-stream";

  const expected = {
    ...(options.expectedUser === undefined ? {} : { expected_user: options.expectedUser }),
    ...(options.expectedTenant === undefined ? {} : { expected_tenant: options.expectedTenant }),
  };
  const slot = await pylonFetch<{ uploadUrl: string; assetId: string }>(
    transport,
    "/api/files/init",
    {
      method: "POST",
      json: {
        filename,
        mimeType: contentType,
        size,
        visibility: options.visibility ?? "private",
        ...expected,
      },
    },
  );

  const base = new URL(transport.baseUrl || "http://localhost");
  const target = new URL(slot.uploadUrl, base);
  const putTimeoutMs = options.timeoutMs ?? DEFAULT_UPLOAD_PUT_TIMEOUT_MS;
  const { put, putBody } = await withTimeoutSignal(
    putTimeoutMs,
    undefined,
    async (signal) => {
      const response =
        target.origin === base.origin
          ? await pylonFetchRaw(transport, `${target.pathname}${target.search}`, {
              method: "PUT",
              body,
              headers: { "Content-Type": contentType },
              signal,
            })
          : await fetch(target.toString(), {
              method: "PUT",
              body,
              headers: { "Content-Type": contentType },
              signal,
            });
      // Read the response body to the end, even an empty 204. Chrome cancels a
      // fetch whose body is never read once the Response is dropped, and
      // DevTools then lists the upload as failed (net::ERR_ABORTED) although
      // the server stored the bytes.
      const bodyText = await response.text().catch(() => "");
      return { put: response, putBody: bodyText };
    },
  );
  if (!put.ok) {
    let message = `Upload of ${filename} failed: ${put.status}`;
    let code: string | undefined;
    try {
      const err = JSON.parse(putBody) as { error?: { code?: string; message?: string } };
      if (err.error?.message) message = err.error.message;
      code = err.error?.code;
    } catch {
      // Not JSON (storage provider XML, proxy page): keep the status text.
    }
    throw new PylonHttpError(message, put.status, code);
  }

  return pylonFetch<UploadedFile>(transport, "/api/files/confirm", {
    method: "POST",
    json: { assetId: slot.assetId, ...expected },
  });
}
