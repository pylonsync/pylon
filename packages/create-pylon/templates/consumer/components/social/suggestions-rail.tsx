"use client";

import { Link } from "@pylonsync/react";
import { Button } from "@/components/ui/button";
import { plural, type Profile } from "@/lib/social";
import { PersonAvatar } from "./person-avatar";

/** The column beside the feed: you, and people to follow. */
export function SuggestionsRail({
  me,
  people,
  appName,
  onFollow,
}: {
  me: Profile | null;
  people: Array<{ profile: Profile; followers: number }>;
  appName: string;
  onFollow: (userId: string) => void;
}) {
  return (
    <div className="sticky top-8">
      {me ? (
        <div className="flex items-center gap-3">
          <Link href={`/u/${me.username}`}>
            <PersonAvatar profile={me} size="md" />
          </Link>
          <div className="min-w-0 flex-1 text-sm">
            <Link href={`/u/${me.username}`} className="block truncate font-semibold">
              {me.username}
            </Link>
            <span className="block truncate text-muted-foreground">{me.displayName}</span>
          </div>
          <Button variant="link" size="xs" className="text-brand" render={<Link href={`/u/${me.username}`} />}>
            Edit profile
          </Button>
        </div>
      ) : null}

      {people.length ? (
        <section aria-labelledby="suggested">
          <div className="mt-6 mb-2 flex items-center justify-between text-sm">
            <h2 id="suggested" className="font-semibold text-muted-foreground">
              Suggested for you
            </h2>
            <Button variant="link" size="xs" className="text-foreground" render={<Link href="/explore" />}>
              See all
            </Button>
          </div>
          <ul className="flex flex-col gap-3">
            {people.map(({ profile, followers }) => (
              <li key={profile.id} className="flex items-center gap-3">
                <Link href={`/u/${profile.username}`}>
                  <PersonAvatar profile={profile} />
                </Link>
                <div className="min-w-0 flex-1 text-sm">
                  <Link href={`/u/${profile.username}`} className="block truncate font-semibold">
                    {profile.username}
                  </Link>
                  <span className="block truncate text-xs text-muted-foreground">
                    {plural(followers, "follower")}
                  </span>
                </div>
                <Button variant="link" size="xs" className="text-brand" onClick={() => onFollow(profile.userId)}>
                  Follow
                </Button>
              </li>
            ))}
          </ul>
        </section>
      ) : null}

      <p className="mt-8 text-xs text-muted-foreground">
        {appName} · Built with{" "}
        <a href="https://pylonsync.com" className="hover:underline">
          Pylon
        </a>
      </p>
    </div>
  );
}
