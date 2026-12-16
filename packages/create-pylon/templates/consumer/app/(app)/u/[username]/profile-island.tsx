"use client";

import { useState } from "react";
import { callFn, Link, useRouter } from "@pylonsync/react";
import { UserX } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { EmptyState } from "@/components/empty-state";
import { EditProfileDialog, type ProfileDraft } from "@/components/social/edit-profile-dialog";
import { GridSkeleton } from "@/components/social/post-grid";
import { ProfileHeader } from "@/components/social/profile-header";
import { ProfilePosts } from "@/components/social/profile-posts";
import { gridTiles } from "@/lib/social-view";
import { SocialGate } from "../../session";
import { uploadPublicPhoto, usePostHandlers, useSocial } from "../../social-data";
import { reportFailure } from "@/lib/report-failure";

/** `/u/:username`: a person's posts, and your saved posts on your own profile. */
export function ProfileIsland({ username }: { username: string }) {
  return (
    <div className="mx-auto w-full max-w-[935px] pb-8 sm:px-5 sm:pt-8">
      <SocialGate fallback={<GridSkeleton />}>
        <LiveProfile username={username.toLowerCase()} />
      </SocialGate>
    </div>
  );
}

function LiveProfile({ username }: { username: string }) {
  const social = useSocial();
  const handlers = usePostHandlers(social);
  const router = useRouter();
  const [editing, setEditing] = useState(false);
  const profile = social.profileByUsername.get(username);

  if (!profile) {
    if (social.loading || social.profiles.length === 0) return <GridSkeleton />;
    return (
      <EmptyState
        icon={<UserX />}
        title="This profile is not available"
        description="The person may have changed their username."
        action={<Button render={<Link href="/" />}>Back to the feed</Button>}
      />
    );
  }

  const mine = profile.userId === social.me;
  const posts = social.postsByAuthor.get(profile.userId) ?? [];
  const saved = mine ? social.posts.filter((p) => social.mySaves.has(p.id)) : null;
  const followers = social.followerCount.get(profile.userId) ?? 0;
  const following = social.following.has(profile.userId);
  const followsYou = social.follows.some((f) => f.followerId === profile.userId && f.followingId === social.me);
  const current = profile.username;

  function save(draft: ProfileDraft) {
    return reportFailure("Your profile did not save", async () => {
      await callFn("updateProfile", { ...draft });
      toast("Profile saved");
      if (draft.username !== current) router.replace(`/u/${draft.username}`);
    });
  }

  const action = mine ? (
    <Button variant="secondary" onClick={() => setEditing(true)}>
      Edit profile
    </Button>
  ) : (
    <Button
      variant={following ? "secondary" : "default"}
      className={following ? undefined : "bg-brand text-white hover:bg-brand/90"}
      disabled={!social.me}
      onClick={() => handlers.onToggleFollow(profile.userId)}
    >
      {following ? "Following" : followsYou ? "Follow back" : "Follow"}
    </Button>
  );

  return (
    <>
      <ProfileHeader
        profile={profile}
        action={action}
        stats={[
          { label: posts.length === 1 ? "post" : "posts", value: posts.length },
          { label: followers === 1 ? "follower" : "followers", value: followers },
          { label: "following", value: social.followingCount.get(profile.userId) ?? 0 },
        ]}
      />
      <ProfilePosts
        key={profile.userId}
        mine={mine}
        posts={gridTiles(social, posts)}
        saved={saved ? gridTiles(social, saved) : null}
      />
      {mine ? (
        <EditProfileDialog
          profile={profile}
          open={editing}
          onOpenChange={setEditing}
          onUploadPhoto={(file) => reportFailure("The photo did not upload", () => uploadPublicPhoto(file))}
          onSave={save}
        />
      ) : null}
    </>
  );
}
