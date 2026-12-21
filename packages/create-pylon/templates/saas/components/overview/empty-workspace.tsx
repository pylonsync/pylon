import { Link } from "@pylonsync/react";
import { FolderPlus, Sparkles } from "lucide-react";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/empty-state";

/**
 * A workspace with no projects. Owners and admins can also add the sample
 * projects.
 */
export function EmptyWorkspace({
  canSeed,
  seeding,
  onSeed,
}: {
  canSeed: boolean;
  seeding: boolean;
  onSeed: () => void;
}) {
  return (
    <EmptyState
      className="border border-dashed"
      icon={<FolderPlus />}
      title="This workspace has no projects"
      description="Create a project, or add two sample projects with tasks to see the board."
      action={
        <div className="flex flex-wrap items-center justify-center gap-2">
          <Button render={<Link href="/dashboard/projects?new=1" />}>Create a project</Button>
          {canSeed ? (
            <Button variant="outline" onClick={onSeed} disabled={seeding}>
              <Sparkles />
              {seeding ? "Adding…" : "Add sample projects"}
            </Button>
          ) : null}
        </div>
      }
    />
  );
}
