// Keeps stdout for the host protocol. See `fenceStdout`.

import { Console } from "node:console";
import { readSync } from "node:fs";

// Bun global used here. Declared locally so apps that type-check this source
// without bun-types still pass `tsc` (same pattern as runtime.ts).
declare const Bun: {
  write(dest: unknown, data: string): unknown;
  stderr: unknown;
  stdout: { writer(): FileSinkLike };
};

interface FileSinkLike {
  write(chunk: string): number;
  flush(): number | Promise<number>;
}

/**
 * The word the host wrote as the first line of stdin. It starts each protocol
 * frame, so the host can tell a frame from anything else that reaches stdout.
 * Empty when the host does not send one. No app code can read it: it is not
 * in the environment, and it is read before an app module loads.
 */
let frameToken = "";

/** Read the token line, byte by byte so that the lines after it stay in the
 *  pipe for the reader loop. */
function readTokenLine(): string {
  const byte = Buffer.alloc(1);
  let line = "";
  while (readSync(0, byte, 0, 1, null) === 1 && byte[0] !== 0x0a) {
    line += byte.toString("latin1");
  }
  return line;
}

// All frames go through one sink. It appends them to one ordered buffer, so
// two large frames of concurrent calls cannot interleave on the pipe.
let sink: FileSinkLike | undefined;

/** Write one protocol frame. This is the only writer of stdout. */
export function writeFrame(json: string): void {
  if (!sink) sink = Bun.stdout.writer();
  sink.write(frameToken ? `${frameToken} ${json}\n` : `${json}\n`);
  // flush() can return a Promise when the pipe is full. The sink keeps the
  // order, so only an error (EPIPE after the host exits) needs handling.
  const flushed = sink.flush();
  if (flushed && typeof (flushed as Promise<number>).then === "function") {
    (flushed as Promise<number>).then(undefined, () => {});
  }
}

/** Console methods that print to stdout in Bun, or that share the counters,
 *  timers and indentation of one that does. */
const STDOUT_METHODS = [
  "assert",
  "count",
  "countReset",
  "dir",
  "dirxml",
  "group",
  "groupCollapsed",
  "groupEnd",
  "table",
  "time",
  "timeEnd",
  "timeLog",
  "trace",
] as const;

/**
 * Keep stdout for protocol frames. Every console method and `process.stdout`
 * write to stderr. A write that still reaches stdout (`Bun.stdout`, file
 * descriptor 1, a child process) has no frame token, and the host drops it.
 *
 * Call it before any app module loads. Safe to call more than once: the entry
 * of a production server bundle calls it, and the runtime's `main()` calls it
 * again.
 */
export function fenceStdout(): void {
  const c = globalThis.console as unknown as Record<string, unknown>;
  if (c.__pylonFenced) return;
  c.__pylonFenced = true;
  if (process.env.PYLON_FRAME_TOKEN === "stdin") {
    delete process.env.PYLON_FRAME_TOKEN;
    frameToken = readTokenLine();
    // From this line on the host takes only frames with the token.
    if (frameToken) writeFrame("");
  }
  Object.defineProperty(process, "stdout", {
    configurable: true,
    enumerable: true,
    get: () => process.stderr,
  });
  const toStderr = (prefix: string) => (...args: unknown[]) => {
    const line = args
      .map((a) => {
        if (typeof a === "string") return a;
        // Error: JSON.stringify yields `{}` because message/stack are
        // non-enumerable. That made `console.error("x:", err)` log as `x: {}`,
        // hiding the real failure from operators. Unwrap by hand.
        if (a instanceof Error) {
          const parts = [a.stack || `${a.name}: ${a.message}`];
          const code = (a as { code?: unknown }).code;
          if (code !== undefined) parts.push(`code=${String(code)}`);
          const cause = (a as { cause?: unknown }).cause;
          if (cause !== undefined) {
            try {
              parts.push(`cause=${cause instanceof Error ? cause.stack || cause.message : JSON.stringify(cause)}`);
            } catch {
              parts.push(`cause=${String(cause)}`);
            }
          }
          return parts.join(" ");
        }
        try {
          return JSON.stringify(a);
        } catch {
          return String(a);
        }
      })
      .join(" ");
    Bun.write(Bun.stderr, `${prefix}${line}\n`);
  };
  c.log = toStderr("");
  c.info = toStderr("");
  c.warn = toStderr("[warn] ");
  c.error = toStderr("[error] ");
  c.debug = toStderr("[debug] ");
  const onStderr = new Console(process.stderr, process.stderr) as unknown as Record<
    string,
    (...args: unknown[]) => unknown
  >;
  for (const name of STDOUT_METHODS) c[name] = onStderr[name].bind(onStderr);
  // Bun's console.write prints its arguments as they are, and returns a size.
  c.write = (...data: (string | Uint8Array)[]) => {
    let size = 0;
    for (const part of data) {
      process.stderr.write(part);
      size += typeof part === "string" ? Buffer.byteLength(part) : part.byteLength;
    }
    return size;
  };
}
