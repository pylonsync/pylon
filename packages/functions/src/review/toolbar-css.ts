// The review toolbar's styles, inside its Shadow DOM. Nothing here can reach
// the page, and the page's styles cannot reach in. A dark pill at the bottom
// right, numbered pins, and a note box; ease-out motion that drops scale and
// movement under reduced motion.

export const TOOLBAR_CSS = `
:host { all: initial; }
* { box-sizing: border-box; font-family: ui-sans-serif, system-ui, -apple-system, "Segoe UI", sans-serif; }
button { font: inherit; color: inherit; background: none; border: 0; margin: 0; padding: 0; cursor: pointer; -webkit-tap-highlight-color: transparent; }
button:disabled { opacity: .4; cursor: default; }
button:focus-visible, a:focus-visible, textarea:focus-visible { outline: 2px solid #8ab4ff; outline-offset: 2px; }
.layer { position: fixed; inset: 0; pointer-events: none; }
.outline { position: fixed; left: 0; top: 0; opacity: 0; border: 2px solid #3b82f6; background: rgba(59,130,246,.08); border-radius: 4px; pointer-events: none; transition: transform 90ms cubic-bezier(.23,1,.32,1), width 90ms cubic-bezier(.23,1,.32,1), height 90ms cubic-bezier(.23,1,.32,1), opacity 120ms cubic-bezier(.23,1,.32,1); }
.pins { position: fixed; inset: 0; pointer-events: none; }
.pin { position: fixed; left: 0; top: 0; width: 22px; height: 22px; border-radius: 999px; background: #3b82f6; color: #fff; font-size: 11.5px; font-weight: 600; display: grid; place-items: center; box-shadow: 0 0 0 2px #fff, 0 2px 8px rgba(0,0,0,.25); pointer-events: auto; transition: scale 120ms cubic-bezier(.23,1,.32,1); }
.pin:active { scale: .92; }
.pin.noshot::after { content: ""; position: absolute; right: -3px; top: -3px; width: 8px; height: 8px; border-radius: 999px; background: #f59e0b; box-shadow: 0 0 0 2px #fff; }
.dock { position: fixed; right: 16px; bottom: 16px; display: flex; flex-direction: column; align-items: flex-end; gap: 8px; pointer-events: none; max-width: calc(100vw - 16px); }
.dock.moved { right: auto; bottom: auto; align-items: flex-start; }
.bar { position: relative; display: flex; align-items: center; gap: 2px; padding: 5px; border-radius: 999px; background: #111; color: #f5f5f5; box-shadow: 0 8px 24px rgba(0,0,0,.28), 0 0 0 1px rgba(255,255,255,.06); pointer-events: auto; font-size: 13px; animation: rise 200ms cubic-bezier(.23,1,.32,1); }
.bar.expired { position: fixed; right: 16px; bottom: 16px; gap: 10px; padding: 8px 8px 8px 14px; max-width: calc(100vw - 32px); }
.label { padding: 0 10px 0 8px; color: #a3a3a3; font-size: 12.5px; white-space: nowrap; max-width: 220px; overflow: hidden; text-overflow: ellipsis; }
.icon { width: 34px; height: 34px; border-radius: 999px; display: grid; place-items: center; color: #d4d4d4; transition: background-color 140ms cubic-bezier(.23,1,.32,1), scale 120ms cubic-bezier(.23,1,.32,1); }
.icon:hover:not(:disabled) { background: rgba(255,255,255,.1); color: #fff; }
.icon:active:not(:disabled) { scale: .94; }
.icon.on { background: #3b82f6; color: #fff; }
.icon svg, .send svg { width: 17px; height: 17px; }
.count { min-width: 22px; height: 22px; padding: 0 6px; border-radius: 999px; background: rgba(255,255,255,.12); color: #fff; font-size: 11.5px; font-weight: 600; display: grid; place-items: center; font-variant-numeric: tabular-nums; margin: 0 4px; }
.send { height: 34px; padding: 0 14px 0 12px; border-radius: 999px; background: #fff; color: #111; display: inline-flex; align-items: center; gap: 6px; font-weight: 500; margin-left: 4px; transition: scale 120ms cubic-bezier(.23,1,.32,1), opacity 140ms; }
.send:active:not(:disabled) { scale: .97; }
.sep { width: 1px; height: 18px; background: rgba(255,255,255,.14); margin: 0 4px; }
.status { max-width: min(400px, calc(100vw - 32px)); pointer-events: auto; }
.status:empty { display: none; }
.grip { width: 18px; height: 34px; display: grid; place-items: center; color: #737373; cursor: grab; touch-action: none; }
.grip svg { width: 14px; height: 14px; }
.muted { color: #a3a3a3; margin-right: 10px; }
.swatches { display: inline-flex; gap: 8px; vertical-align: middle; }
.swatch { width: 20px; height: 20px; border-radius: 999px; box-shadow: 0 0 0 2px #111; }
.swatch.on { box-shadow: 0 0 0 2px #111, 0 0 0 4px #fff; }
.tag { position: fixed; left: 0; top: 0; opacity: 0; padding: 3px 8px; border-radius: 6px; background: #111; color: #fff; font-size: 11.5px; white-space: nowrap; max-width: 320px; overflow: hidden; text-overflow: ellipsis; pointer-events: none; }
.tag.on, .outline.on { opacity: 1; }
.marks { position: fixed; inset: 0; pointer-events: none; }
.mark { position: fixed; left: 0; top: 0; border: 2px solid #16a34a; background: rgba(22,163,74,.08); border-radius: 4px; }
.dragbox { position: fixed; left: 0; top: 0; opacity: 0; border: 2px dashed #16a34a; background: rgba(22,163,74,.06); border-radius: 4px; pointer-events: none; }
.dragbox.on { opacity: 1; }
.preview { position: fixed; left: 0; top: 0; opacity: 0; width: 250px; padding: 8px 10px; border-radius: 10px; background: #111; color: #f5f5f5; font-size: 12.5px; line-height: 1.4; display: grid; gap: 3px; pointer-events: none; transition: opacity 120ms cubic-bezier(.23,1,.32,1); }
.preview.on { opacity: 1; }
.preview strong { font-weight: 600; font-size: 11.5px; color: #a3a3a3; }
.preview em { font-style: normal; color: #a3a3a3; font-size: 11.5px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.what { font-size: 12px; color: #525252; margin: 0 2px 8px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.chips { display: flex; flex-wrap: wrap; gap: 4px; margin-top: 8px; }
.chip { height: 26px; padding: 0 10px; border-radius: 999px; font-size: 12px; color: #404040; box-shadow: inset 0 0 0 1px #e5e5e5; transition: background-color 120ms; }
.chip:hover { background: #f5f5f5; }
.chip.on { background: #111; color: #fff; box-shadow: none; }
.msg { padding: 9px 12px; border-radius: 12px; background: #111; color: #f5f5f5; font-size: 12.5px; line-height: 1.45; box-shadow: 0 8px 24px rgba(0,0,0,.22); animation: rise 180ms cubic-bezier(.23,1,.32,1); }
.msg.hint { color: #c4c4c4; }
.msg.error { box-shadow: 0 8px 24px rgba(0,0,0,.22), inset 3px 0 0 #ef4444; }
.msg a { color: #8ab4ff; text-decoration: underline; text-underline-offset: 2px; }
.link { color: #8ab4ff; margin-left: 10px; text-decoration: underline; text-underline-offset: 2px; font-size: 12.5px; }
.link.danger { color: #ef4444; margin-left: 0; }
.box { position: fixed; left: 0; top: 0; padding: 10px; border-radius: 14px; background: #fff; color: #111; box-shadow: 0 12px 32px rgba(0,0,0,.22), 0 0 0 1px rgba(0,0,0,.06); pointer-events: auto; animation: pop 160ms cubic-bezier(.23,1,.32,1); transform-origin: top center; }
.box textarea { display: block; width: 100%; resize: none; border: 1px solid #e5e5e5; border-radius: 10px; padding: 8px 10px; font: 14px/1.4 ui-sans-serif, system-ui, sans-serif; color: #111; background: #fff; outline: none; }
.box textarea:focus { border-color: #a3a3a3; }
.row { display: flex; align-items: center; gap: 6px; margin-top: 8px; }
.grow { flex: 1; }
.ghost, .primary { height: 32px; padding: 0 12px; border-radius: 999px; font-size: 13px; font-weight: 500; transition: scale 120ms cubic-bezier(.23,1,.32,1), background-color 140ms; }
.ghost { color: #404040; }
.ghost:hover { background: #f5f5f5; }
.primary { background: #111; color: #fff; }
.primary:active, .ghost:active { scale: .97; }
@keyframes rise { from { opacity: 0; transform: translateY(6px); } }
@keyframes pop { from { opacity: 0; scale: .95; } }
@media (hover: none) {
  .label { display: none; }
  .chip { height: 34px; }
  .icon { width: 40px; height: 40px; }
  .send { height: 40px; }
  .pin { width: 28px; height: 28px; font-size: 13px; }
  .box textarea { font-size: 16px; }
}
@media (max-width: 480px) {
  .dock, .dock.moved { left: 8px; right: 8px; top: auto; bottom: 10px; align-items: stretch; }
  .bar { justify-content: space-between; overflow-x: auto; }
  .grip { display: none; }
  .status { max-width: none; }
}
@media (prefers-reduced-motion: reduce) {
  .bar, .msg, .box { animation: fade 120ms ease-out; }
  .outline { transition: opacity 120ms ease-out; }
  .icon:active, .send:active, .primary:active, .ghost:active, .pin:active { scale: 1; }
  @keyframes fade { from { opacity: 0; } }
}
`;
