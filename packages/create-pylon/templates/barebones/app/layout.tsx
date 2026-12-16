import type { ReactNode } from "react";
import { THEME_SCRIPT } from "@/lib/theme-script";

// The root layout is the document shell for every route. The notes frame
// lives in the route group layout `app/(app)/layout.tsx`, and the design
// reference in `app/internal/layout.tsx`.
interface LayoutProps {
  children: ReactNode;
}

export default function RootLayout({ children }: LayoutProps) {
  return (
    // The theme script sets the `dark` class before React hydrates.
    <html lang="en" suppressHydrationWarning>
      <head>
        <meta charSet="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <script dangerouslySetInnerHTML={{ __html: THEME_SCRIPT }} />
        {/* No <title> here: each page's `metadata` sets it. Tailwind is
            compiled by Pylon from app/globals.css and the stylesheet link is
            injected here automatically. */}
      </head>
      <body className="min-h-dvh bg-background text-foreground antialiased">{children}</body>
    </html>
  );
}
