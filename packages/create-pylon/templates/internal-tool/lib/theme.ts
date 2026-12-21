"use client";

import { useCallback, useEffect, useState } from "react";
import { THEME_KEY } from "@/lib/theme-script";

export type Theme = "light" | "dark" | "system";

function readTheme(): Theme {
  try {
    const saved = window.localStorage.getItem(THEME_KEY);
    if (saved === "light" || saved === "dark") return saved;
  } catch {
    // Storage is blocked (private mode in some browsers): use the system theme.
  }
  return "system";
}

function applyTheme(theme: Theme) {
  const dark =
    theme === "dark" || (theme === "system" && window.matchMedia("(prefers-color-scheme: dark)").matches);
  document.documentElement.classList.toggle("dark", dark);
}

/**
 * The saved theme and a setter that saves and applies it. With "system", the
 * page follows the operating system setting, also when it changes.
 * `theme` is null until the first render in the browser.
 */
export function useTheme(): [Theme | null, (theme: Theme) => void] {
  const [theme, setThemeState] = useState<Theme | null>(null);

  useEffect(() => {
    setThemeState(readTheme());
  }, []);

  useEffect(() => {
    if (theme === null) return;
    applyTheme(theme);
    if (theme !== "system") return;
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const follow = () => applyTheme("system");
    media.addEventListener("change", follow);
    return () => media.removeEventListener("change", follow);
  }, [theme]);

  const setTheme = useCallback((next: Theme) => {
    try {
      if (next === "system") window.localStorage.removeItem(THEME_KEY);
      else window.localStorage.setItem(THEME_KEY, next);
    } catch {
      // The choice applies to this page only.
    }
    setThemeState(next);
  }, []);

  return [theme, setTheme];
}
