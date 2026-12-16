import { Link } from "@pylonsync/react";
import type { Profile } from "@/lib/social";
import { PersonAvatar } from "./person-avatar";

/** People who posted in the last 48 hours, in a row above the feed. */
export function RecentStrip({ people }: { people: Profile[] }) {
  if (people.length === 0) return null;
  return (
    <ul aria-label="Recent posters" className="flex gap-3 overflow-x-auto px-3 pt-2 pb-4 sm:px-0">
      {people.map((profile) => (
        <li key={profile.userId} className="w-[74px] shrink-0">
          <Link href={`/u/${profile.username}`} className="flex flex-col items-center gap-1">
            <PersonAvatar profile={profile} size="lg" ring />
            <span className="w-full truncate text-center text-xs">{profile.username}</span>
          </Link>
        </li>
      ))}
    </ul>
  );
}
