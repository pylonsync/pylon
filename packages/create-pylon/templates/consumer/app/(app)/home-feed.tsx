"use client";

import type { ReactNode } from "react";
import { Camera } from "lucide-react";
import { EmptyState } from "@/components/empty-state";
import { PostCard } from "@/components/social/post-card";
import { FeedSkeleton } from "@/components/social/post-grid";
import { RecentStrip } from "@/components/social/recent-strip";
import { SuggestionsRail } from "@/components/social/suggestions-rail";
import { homeFeed, recentPosters, suggestions, type Profile } from "@/lib/social";
import { postView } from "@/lib/social-view";
import { SITE } from "@/lib/site";
import { SocialGate } from "./session";
import { usePostHandlers, useSocial } from "./social-data";

/** `/`: posts by the people you follow, and people to follow beside them. */
export function HomeFeed() {
  return (
    <SocialGate fallback={<HomeFrame />}>
      <LiveHome />
    </SocialGate>
  );
}

function LiveHome() {
  const social = useSocial();
  const handlers = usePostHandlers(social);
  const feed = homeFeed(social.posts, social.following, social.me);
  const recent = recentPosters(social.posts)
    .slice(0, 8)
    .map((id) => social.profileByUser.get(id))
    .filter((p): p is Profile => Boolean(p));
  const people = suggestions(social.profiles, social.follows, social.following, social.me, 5).map((profile) => ({
    profile,
    followers: social.followerCount.get(profile.userId) ?? 0,
  }));

  return (
    <HomeFrame
      recent={<RecentStrip people={recent} />}
      rail={
        <SuggestionsRail
          appName={SITE.name}
          me={social.myProfile}
          people={people}
          onFollow={handlers.onToggleFollow}
        />
      }
    >
      {social.loading ? (
        <FeedSkeleton />
      ) : feed.posts.length === 0 ? (
        <EmptyState icon={<Camera />} title="No posts yet" description="Share the first photo with Create." />
      ) : (
        <>
          {feed.everyone ? (
            <p className="px-3 pb-2 text-sm text-muted-foreground sm:px-0">
              This shows posts from everyone. Follow people to see only their posts.
            </p>
          ) : null}
          <div className="flex flex-col gap-4">
            {feed.posts.map((post) => (
              <PostCard key={post.id} view={postView(social, post)} handlers={handlers} />
            ))}
          </div>
        </>
      )}
    </HomeFrame>
  );
}

function HomeFrame({ children, rail, recent }: { children?: ReactNode; rail?: ReactNode; recent?: ReactNode }) {
  return (
    <div className="mx-auto flex w-full max-w-[935px] justify-center gap-16 pt-2 sm:pt-6">
      <div className="w-full min-w-0 max-w-[470px]">
        {recent}
        {children ?? <FeedSkeleton />}
      </div>
      <aside className="hidden w-[320px] shrink-0 pt-6 lg:block">{rail}</aside>
    </div>
  );
}
