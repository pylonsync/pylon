import type { CSSProperties, ReactNode } from "react";
import { siteConfig } from "@/lib/site.config";

interface LayoutProps {
  children: ReactNode;
}

// The root layout is only the document shell: <html>, <head>, <body>, and the
// site-wide theme variables. Each section owns its chrome in its own layout:
// `(marketing)/layout.tsx` adds the nav + footer, `(auth)/layout.tsx` the
// split-screen frame for /login + /signup, and `dashboard/layout.tsx` the
// sidebar shell.
export default function RootLayout({ children }: LayoutProps) {
  return (
    <html
      lang="en"
      // The brand colors come from lib/site.config.ts. They are inline CSS
      // variables on <html>, so they override the globals.css defaults and a
      // change to the config re-themes the site with no CSS edit.
      style={
        {
          "--brand": siteConfig.colors.brand,
          "--brand-soft": siteConfig.colors.brandSoft,
          "--paper": siteConfig.colors.paper,
        } as CSSProperties
      }
    >
      <head>
        <meta charSet="utf-8" />
        {/* viewport-fit=cover lets the page fill the screen behind the notch;
            the shell pads its content back with env(safe-area-inset-*).
            resizes-content makes the Android keyboard shrink the layout. */}
        <meta
          name="viewport"
          content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content"
        />
        {/* The app is light in both OS color schemes, so the browser chrome
            matches the white top bars in both. */}
        <meta name="color-scheme" content="light" />
        <meta name="theme-color" content="#ffffff" />
        {/* No <title> here: each page's `metadata` or `generateMetadata` sets
            it. A title in the layout renders first and wins over the page's. */}
        {/* Inter is declared in app.ts (`fonts: [font({ family: "Inter" })]`)
            and self-hosted by the build. The runtime injects the @font-face,
            the preload link, a size-adjusted fallback, and the Tailwind
            stylesheet here. */}
      </head>
      <body className="flex min-h-svh flex-col bg-background text-foreground antialiased">
        {children}
      </body>
    </html>
  );
}
