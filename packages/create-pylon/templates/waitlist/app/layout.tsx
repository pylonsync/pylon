import type { CSSProperties, ReactNode } from "react";
import { siteConfig } from "@/lib/site.config";

// The root layout is only the document shell: <html>, <head>, <body>, and the
// site-wide theme variables. Section chrome lives in route-group layouts:
// `(marketing)/layout.tsx` adds the nav and footer for the marketing pages.
// /login and /dashboard sit outside the group and bring their own chrome.
export default function RootLayout({ children }: { children: ReactNode }) {
  const { colors } = siteConfig;
  return (
    <html
      lang="en"
      // The site is dark. `.dark` in globals.css maps every kit token onto the
      // brand palette.
      className="dark"
      // The brand colors come from lib/site.config.ts. They are inline CSS
      // variables, so they win over the defaults in globals.css.
      style={
        {
          "--brand": colors.brand,
          "--brand-soft": colors.brandSoft,
          "--paper": colors.paper,
          "--ink": colors.ink,
        } as CSSProperties
      }
    >
      <head>
        <meta charSet="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        {/* No <title> here: each page's exported `metadata` sets it. */}
        {/* Inter, Space Grotesk and JetBrains Mono are declared in app.ts
            (fonts: [...]). The build self-hosts them and injects @font-face,
            the preload links and a size-adjusted fallback here. */}
        {/* Tailwind is compiled by Pylon from app/globals.css and injected here. */}
      </head>
      <body className="flex min-h-dvh flex-col bg-background text-foreground antialiased">
        {children}
      </body>
    </html>
  );
}
