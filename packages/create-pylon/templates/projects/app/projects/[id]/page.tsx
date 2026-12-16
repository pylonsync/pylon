import type { Metadata, PageProps } from "@pylonsync/react";
import { BRAND } from "@/lib/brand";
import { ProjectView } from "./project-view";

export const metadata: Metadata = {
  title: `Project · ${BRAND.name}`,
  robots: "noindex",
};

/**
 * `app/projects/[id]/page.tsx` -> `/projects/:id`. `?task=<id>` opens that
 * task, as ⌘K does for a task result. ProjectView reads it from the URL.
 */
export default function ProjectPage({ params }: PageProps<{ id: string }>) {
  return <ProjectView projectId={params.id} />;
}
