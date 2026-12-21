"use client";

import type { ReactNode } from "react";
import { formatCount, type Profile } from "@/lib/social";
import { PersonAvatar } from "./person-avatar";

export interface ProfileStat {
  label: string;
  value: number;
}

/** The photo, username, the main button, the counts, the name, and the bio. */
export function ProfileHeader({
  profile,
  stats,
  action,
}: {
  profile: Profile;
  stats: ProfileStat[];
  /** Edit profile on your own page, Follow on someone else's. */
  action: ReactNode;
}) {
  return (
    <>
      <header className="flex gap-6 px-4 pt-4 sm:gap-20 sm:px-12 sm:pt-0">
        <PersonAvatar profile={profile} size="xl" />
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-3 sm:gap-5">
            <h1 className="truncate text-xl">{profile.username}</h1>
            {action}
          </div>
          <ul className="mt-5 hidden gap-10 text-base sm:flex">
            {stats.map((s) => (
              <li key={s.label}>
                <span className="font-semibold tabular-nums">{formatCount(s.value)}</span> {s.label}
              </li>
            ))}
          </ul>
          <p className="mt-4 text-sm font-semibold">{profile.displayName}</p>
          {profile.bio ? <p className="mt-0.5 text-sm whitespace-pre-line">{profile.bio}</p> : null}
        </div>
      </header>
      <ul className="mt-6 flex justify-around border-y py-3 text-center text-sm sm:hidden">
        {stats.map((s) => (
          <li key={s.label}>
            <span className="block font-semibold tabular-nums">{formatCount(s.value)}</span>
            <span className="text-muted-foreground">{s.label}</span>
          </li>
        ))}
      </ul>
    </>
  );
}
