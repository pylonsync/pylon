import type { Metadata, PageProps } from "@pylonsync/react";
import { PostPageIsland } from "./post-page-island";
import { SITE } from "@/lib/site";

export const metadata: Metadata = {
  title: `Post · ${SITE.name}`,
};

// `app/(app)/p/[id]/page.tsx` → `/p/:id`. One post with all its comments.
export default function PostPage({ params }: PageProps<{ id: string }>) {
  return <PostPageIsland postId={params.id} />;
}
