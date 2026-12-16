import { type Metadata } from "@pylonsync/react";
import { Items } from "./items-client";

export const metadata: Metadata = {
  title: "__APP_NAME__",
  description: "A Pylon app with one entity, a live list and optimistic writes.",
};

// `app/(app)/page.tsx` is `/`. The heading renders on the server. `<Items>` is
// a client island: it starts a guest session and runs the live query and the
// optimistic writes in the browser. Edit `components/` for the UI and `app.ts`
// for the data model.
export default function IndexPage() {
  return (
    <div className="flex flex-1 flex-col gap-8">
      <header className="flex flex-col gap-1.5">
        <h1 className="text-2xl font-semibold tracking-tight">Items</h1>
        <p className="text-sm text-muted-foreground">
          Items are saved to Pylon and sync to every open tab.
        </p>
      </header>
      <Items />
    </div>
  );
}
