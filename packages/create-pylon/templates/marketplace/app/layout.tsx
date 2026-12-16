import type { ReactNode } from "react";

// Root layout: the document shell for every route. The header and the footer
// live in `app/(market)/layout.tsx`. Server-rendered; Pylon's SSR head adapter injects the
// compiled Tailwind <link> from app/globals.css and the fonts from app.ts.
//
// The inline script sets the `dark` class before the first paint, from the
// saved choice (client/ThemeToggle.tsx) or the system setting.
export default function RootLayout({ children }: { children: ReactNode }) {
  return (
    <html lang="en" suppressHydrationWarning>
      <head>
        <meta charSet="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <script
          dangerouslySetInnerHTML={{
            __html:
              "try{var t=localStorage.getItem('reprise:theme');var d=t==='dark'||(t!=='light'&&matchMedia('(prefers-color-scheme: dark)').matches);document.documentElement.classList.toggle('dark',d)}catch(e){}",
          }}
        />
        <meta name="theme-color" content="#f5f2ed" media="(prefers-color-scheme: light)" />
        <meta name="theme-color" content="#191714" media="(prefers-color-scheme: dark)" />
      </head>
      <body className="min-h-screen bg-background text-foreground antialiased">{children}</body>
    </html>
  );
}
