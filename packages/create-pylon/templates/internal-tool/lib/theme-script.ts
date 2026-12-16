/** The localStorage key for the saved theme. */
export const THEME_KEY = "__APP_NAME_KEBAB__:theme";

/**
 * Sets the `dark` class before the first paint, so a dark page does not
 * flash light. `app/layout.tsx` puts it in a <script> in the <head>.
 * `useTheme()` in lib/theme.ts keeps it in step after that.
 */
export const THEME_SCRIPT = `try{var t=localStorage.getItem(${JSON.stringify(THEME_KEY)});var d=t==="dark"||(t!=="light"&&matchMedia("(prefers-color-scheme: dark)").matches);document.documentElement.classList.toggle("dark",d)}catch(e){}`;
