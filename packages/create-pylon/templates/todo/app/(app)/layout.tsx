import type { ReactNode } from "react";
import { Toaster } from "@/components/ui/toast";

// The layout for the product pages: a centered column, and the toasts. The
// page renders on the server first, then hydrates into the live todo list.
// `(app)` is a route group, so it does not show in the URL.
export default function AppLayout({ children }: { children: ReactNode }) {
  return (
    <main className="mx-auto flex min-h-dvh w-full max-w-xl flex-col px-4 py-12 sm:py-16">
      {children}
      <Toaster />
    </main>
  );
}
