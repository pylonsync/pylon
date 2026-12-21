import { Building2 } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";

/** Shown when the session has no active workspace. */
export function NoWorkspace() {
  return (
    <EmptyState
      className="border border-dashed"
      icon={<Building2 />}
      title="No workspace is open"
      description="Each workspace keeps its own projects and members. Open the dashboard to pick one or create one."
      action={<Button render={<a href="/dashboard" />}>Open the dashboard</Button>}
    />
  );
}
