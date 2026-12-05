// Builds the review toolbar into the runtime crate, which embeds the files
// (crates/runtime/src/frontend/review.rs). Run after changing anything in
// src/review: `bun run build:review` in packages/functions. The built files
// are committed, so building the runtime does not need Bun; a test checks
// they match this source.

import path from "node:path";

const here = path.dirname(new URL(import.meta.url).pathname);
export const OUT_DIR = path.resolve(here, "../../../../crates/runtime/assets/review");

export async function buildReview(outdir: string = OUT_DIR): Promise<{ toolbar: string; loader: string }> {
  const toolbar = await Bun.build({ entrypoints: [path.join(here, "entry.ts")], target: "browser", format: "iife", minify: true });
  const loader = await Bun.build({ entrypoints: [path.join(here, "loader.ts")], target: "browser", format: "iife", minify: true });
  if (!toolbar.success || !loader.success) {
    throw new Error([...toolbar.logs, ...loader.logs].map(String).join("\n"));
  }
  const out = { toolbar: await toolbar.outputs[0].text(), loader: await loader.outputs[0].text() };
  if (outdir) {
    await Bun.write(path.join(outdir, "review.js"), out.toolbar);
    await Bun.write(path.join(outdir, "review-loader.js"), out.loader);
  }
  return out;
}

if (import.meta.main) {
  const out = await buildReview();
  console.log(`review.js ${out.toolbar.length} bytes, review-loader.js ${out.loader.length} bytes -> ${OUT_DIR}`);
}
