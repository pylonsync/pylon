import React from "react";
import { THEME_SCRIPT } from "@/lib/theme-script";

interface LayoutProps {
  children: React.ReactNode;
}

/**
 * The document shell. The app chrome (sidebar, command palette, shortcuts)
 * is in `app/workspace.tsx`, because it needs the synced data.
 *
 * The inline script sets the `dark` class before the first paint, from the
 * theme saved in the account menu or from the system setting.
 */
export default function RootLayout({ children }: LayoutProps) {
  return (
    <html lang="en" suppressHydrationWarning>
      <head>
        <meta charSet="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
        <script dangerouslySetInnerHTML={{ __html: THEME_SCRIPT }} />
        {/* No <title> here: each page's `metadata` sets "<Page> · <Brand>".
            A title in the layout renders first and wins over the page's. */}
        {/* Pylon compiles Tailwind from app/globals.css and injects the
            stylesheet link here. The typeface is declared in app.ts
            (fonts: [...]); the build self-hosts it and injects the
            @font-face, the preload link, and a size-adjusted fallback. */}
      </head>
      <body className="h-full">{children}</body>
    </html>
  );
}
