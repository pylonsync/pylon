# Vendored code

`modern-screenshot.mjs` is modern-screenshot 4.7.0
(https://github.com/qq15725/modern-screenshot), MIT license, copyright
2021-present wxm. The license is `modern-screenshot.LICENSE`. The file is
`dist/index.mjs` from the npm package, unchanged; `modern-screenshot.d.mts`
is its `dist/index.d.mts`.

It is bundled only into the review toolbar (`/_pylon/review.js`), which a
browser loads only while a person reviews an app with a review pass. It
rasterizes the visible page for each note's screenshot. To update it, copy
both files from a newer npm release and rebuild the toolbar
(`bun run build:review` in packages/functions).
