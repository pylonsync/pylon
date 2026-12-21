import { type Metadata } from "@pylonsync/react";
import { TodoApp } from "./todo-app";

// Export `metadata` (static) or `generateMetadata(props)` (dynamic) from a
// page or a layout. Pylon renders the <title> and <meta> tags on the server.
export const metadata: Metadata = {
  title: "__APP_NAME__",
  description: "A todo list that saves to Pylon and syncs to every open tab.",
};

// `app/(app)/page.tsx` is `/`. The heading renders on the server, so it is in
// the HTML. `<TodoApp>` is a client island: it starts a guest session and runs
// the live query and the optimistic writes in the browser.
export default function IndexPage() {
  return (
    <div className="flex flex-1 flex-col gap-8">
      <header className="flex flex-col gap-1.5">
        <h1 className="text-2xl font-semibold tracking-tight">Todos</h1>
        <p className="text-sm text-muted-foreground">
          Your todos save to Pylon and sync to every open tab.
        </p>
      </header>
      <TodoApp />
    </div>
  );
}
