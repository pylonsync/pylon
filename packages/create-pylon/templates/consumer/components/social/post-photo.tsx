"use client";

import { useState } from "react";
import { Heart } from "lucide-react";
import { cn } from "@/lib/utils";
import type { Post } from "@/lib/social";

/** The photo. A double tap likes the post and shows a heart over it. */
export function PostPhoto({
  post,
  onLike,
  className,
  fit = "cover",
}: {
  post: Post;
  onLike: () => void;
  className?: string;
  fit?: "cover" | "contain";
}) {
  const [pops, setPops] = useState(0);
  return (
    <div
      className={cn("relative overflow-hidden bg-muted select-none", className)}
      onDoubleClick={() => {
        onLike();
        setPops((n) => n + 1);
      }}
    >
      <img
        src={post.imageUrl}
        alt={post.caption ?? ""}
        loading="lazy"
        draggable={false}
        className={cn("size-full", fit === "cover" ? "object-cover" : "object-contain")}
      />
      {pops > 0 ? (
        <span key={pops} className="pointer-events-none absolute inset-0 grid place-items-center">
          <Heart className="heart-pop size-24 fill-white text-white drop-shadow-lg" strokeWidth={1} />
        </span>
      ) : null}
    </div>
  );
}
