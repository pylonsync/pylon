// The command that runs a binary at `path` with `args`, quoted for the
// shell a developer uses on `platform` (a `process.platform` value):
// PowerShell on Windows, a POSIX shell elsewhere. `args` are plain words
// and are not quoted.

export function commandLine(path, args, platform) {
  if (platform === "win32") {
    // A quoted path in PowerShell is a string; `&` runs it. Inside single
    // quotes, an apostrophe is written twice.
    return `& '${path.replaceAll("'", "''")}' ${args}`;
  }
  return `'${path.replaceAll("'", "'\\''")}' ${args}`;
}
