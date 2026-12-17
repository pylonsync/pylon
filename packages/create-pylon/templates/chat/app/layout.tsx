import type { ReactNode } from "react";

interface LayoutProps {
  children: ReactNode;
}

// Full-height document shell. The chat fills the viewport; 404 and error
// pages center themselves inside it.
export default function RootLayout({ children }: LayoutProps) {
  return (
    <html lang="en" className="h-full">
      <head>
        <meta charSet="utf-8" />
        <meta
          name="viewport"
          content="width=device-width, initial-scale=1, viewport-fit=cover, interactive-widget=resizes-content"
        />
        <meta name="theme-color" content="#fbfaf8" />
        <title>__APP_NAME__</title>
      </head>
      <body className="h-full bg-background text-foreground antialiased">{children}</body>
    </html>
  );
}
