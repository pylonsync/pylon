"use client";

import { Bookmark, Camera, Grid3x3 } from "lucide-react";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { EmptyState } from "@/components/empty-state";
import type { GridTile } from "@/lib/social-view";
import { PostGrid } from "./post-grid";

/**
 * The posts under a profile. Your own profile also has a Saved tab, which
 * only you can see.
 */
export function ProfilePosts({
  posts,
  saved,
  mine,
}: {
  posts: GridTile[];
  /** Your saved posts. Null on someone else's profile. */
  saved: GridTile[] | null;
  mine: boolean;
}) {
  return (
    <Tabs defaultValue="posts" className="mt-2 gap-0 sm:mt-11">
      <TabsList variant="line" aria-label="Profile" className="h-12 w-full justify-center gap-10 border-t">
        <TabsTrigger value="posts" className="flex-none">
          <Grid3x3 />
          Posts
          <span className="text-xs text-muted-foreground tabular-nums">{posts.length}</span>
        </TabsTrigger>
        {saved ? (
          <TabsTrigger value="saved" className="flex-none">
            <Bookmark />
            Saved
            <span className="text-xs text-muted-foreground tabular-nums">{saved.length}</span>
          </TabsTrigger>
        ) : null}
      </TabsList>
      <TabsContent value="posts" className="pt-1">
        {posts.length ? (
          <PostGrid tiles={posts} />
        ) : (
          <EmptyState
            icon={<Camera />}
            title="No posts yet"
            description={mine ? "Share your first photo with Create." : undefined}
          />
        )}
      </TabsContent>
      {saved ? (
        <TabsContent value="saved" className="pt-1">
          {saved.length ? (
            <PostGrid tiles={saved} />
          ) : (
            <EmptyState
              icon={<Bookmark />}
              title="Nothing saved"
              description="Save a post with the bookmark. Only you can see what you save."
            />
          )}
        </TabsContent>
      ) : null}
    </Tabs>
  );
}
