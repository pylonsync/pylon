"use client";

import { Link } from "@pylonsync/react";
import { ImageOff } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Skeleton } from "@/components/ui/skeleton";
import { EmptyState } from "@/components/empty-state";
import { PostDetail } from "@/components/social/post-detail";
import { PostGrid } from "@/components/social/post-grid";
import { gridTiles, postView } from "@/lib/social-view";
import { SocialGate } from "../../session";
import { usePostHandlers, useSocial } from "../../social-data";

const Placeholder = () => <Skeleton className="aspect-[4/3] w-full rounded-none sm:rounded-md" />;

/** `/p/:id`: one post with every comment, and more posts by the same person. */
export function PostPageIsland({ postId }: { postId: string }) {
  return (
    <div className="mx-auto w-full max-w-[935px] py-0 sm:px-5 sm:py-8">
      <SocialGate fallback={<Placeholder />}>
        <LivePost postId={postId} />
      </SocialGate>
    </div>
  );
}

function LivePost({ postId }: { postId: string }) {
  const social = useSocial();
  const handlers = usePostHandlers(social);
  const post = social.posts.find((p) => p.id === postId);
  if (!post) {
    if (social.loading) return <Placeholder />;
    return (
      <EmptyState
        icon={<ImageOff />}
        title="This post is not available"
        description="The author may have deleted it."
        action={<Button render={<Link href="/" />}>Back to the feed</Button>}
      />
    );
  }

  const view = postView(social, post);
  const more = (social.postsByAuthor.get(post.authorId) ?? []).filter((p) => p.id !== post.id).slice(0, 6);
  return (
    <>
      <PostDetail view={view} canFollow={!view.mine && Boolean(social.me)} handlers={handlers} />
      {more.length ? (
        <section aria-labelledby="more-posts" className="mt-12 border-t pt-8">
          <h2 id="more-posts" className="mb-4 px-3 text-sm font-semibold text-muted-foreground sm:px-0">
            More posts from{" "}
            <Link href={`/u/${view.username}`} className="text-foreground hover:underline">
              {view.username}
            </Link>
          </h2>
          <PostGrid tiles={gridTiles(social, more)} />
        </section>
      ) : null}
    </>
  );
}
