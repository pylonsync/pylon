import { Link } from "@pylonsync/react";
import { Heart, MessageCircle } from "lucide-react";
import { Skeleton } from "@/components/ui/skeleton";
import { formatCount } from "@/lib/social";
import type { GridTile } from "@/lib/social-view";

/** Square tiles, three across. Hover shows the like and comment counts. */
export function PostGrid({ tiles }: { tiles: GridTile[] }) {
  return (
    <ul className="grid grid-cols-3 gap-1">
      {tiles.map(({ post, likes, comments }) => (
        <li key={post.id}>
          <Link href={`/p/${post.id}`} className="group relative block aspect-square overflow-hidden bg-muted">
            <img src={post.imageUrl} alt={post.caption ?? ""} loading="lazy" className="size-full object-cover" />
            <span className="absolute inset-0 hidden items-center justify-center gap-6 bg-black/35 text-base font-bold text-white group-hover:flex">
              <span className="flex items-center gap-1.5">
                <Heart className="size-5 fill-white" />
                {formatCount(likes)}
              </span>
              <span className="flex items-center gap-1.5">
                <MessageCircle className="size-5 -scale-x-100 fill-white" />
                {formatCount(comments)}
              </span>
            </span>
          </Link>
        </li>
      ))}
    </ul>
  );
}

/** Grey tiles in the shape of the grid, while posts load. */
export function GridSkeleton({ count = 9 }: { count?: number }) {
  return (
    <ul className="grid grid-cols-3 gap-1" aria-hidden="true">
      {Array.from({ length: count }, (_, i) => (
        <li key={i}>
          <Skeleton className="aspect-square rounded-none" />
        </li>
      ))}
    </ul>
  );
}

/** Two posts in the shape of the feed, while posts load. */
export function FeedSkeleton() {
  return (
    <div className="flex flex-col gap-6" aria-hidden="true">
      {[0, 1].map((i) => (
        <div key={i}>
          <div className="flex items-center gap-2.5 px-3 py-3 sm:px-0">
            <Skeleton className="size-8 rounded-full" />
            <Skeleton className="h-3 w-28" />
          </div>
          <Skeleton className="aspect-square w-full rounded-none sm:rounded-sm" />
        </div>
      ))}
    </div>
  );
}
