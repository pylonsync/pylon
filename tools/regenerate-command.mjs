// The command that runs a binary at `path` with `args`, quoted for the
// shell a developer uses on `platform` (a `process.platform` value):
// PowerShell on Windows, a POSIX shell elsewhere. `args` are plain words
// and are not quoted.

export function commandLine(path, args, platform) {
  if (platform === "win32") {
    // A quoted path in PowerShell is a string; `&` runs it. PowerShell reads
    // the ASCII apostrophe and the curly single quotes U+2018 to U+201B as
    // single quotes. Inside single quotes, each of them is written twice.
    return `& '${path.replace(/['\u2018-\u201B]/g, "$&$&")}' ${args}`;
  }
  return `'${path.replaceAll("'", "'\\''")}' ${args}`;
}
