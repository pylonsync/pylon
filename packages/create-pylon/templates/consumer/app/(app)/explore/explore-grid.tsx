"use client";

import { Camera } from "lucide-react";
import { EmptyState } from "@/components/empty-state";
import { GridSkeleton, PostGrid } from "@/components/social/post-grid";
import { gridTiles } from "@/lib/social-view";
import { SocialGate } from "../session";
import { useSocial } from "../social-data";

/** `/explore`: every post, newest first. */
export function ExploreGrid() {
  return (
    <div className="mx-auto w-full max-w-[935px] px-0 py-2 sm:px-5 sm:py-8">
      <SocialGate fallback={<GridSkeleton count={12} />}>
        <LiveExplore />
      </SocialGate>
    </div>
  );
}

function LiveExplore() {
  const social = useSocial();
  if (social.loading) return <GridSkeleton count={12} />;
  if (social.posts.length === 0) {
    return <EmptyState icon={<Camera />} title="No posts yet" description="Share the first photo with Create." />;
  }
  return <PostGrid tiles={gridTiles(social, social.posts)} />;
}
