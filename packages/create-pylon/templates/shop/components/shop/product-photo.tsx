"use client";

import { useState } from "react";

/**
 * A product photo from lib/site.config.ts. If the file is missing, the frame
 * shows the product name on the stone background instead of a broken image.
 */
export function ProductPhoto({ image, name, className }: { image: string; name: string; className?: string }) {
  const [failed, setFailed] = useState(false);
  if (failed || !image) {
    return (
      <div className="grid size-full place-items-center p-6 text-center">
        <span className="font-display text-[1.75rem] font-light text-ink/40">{name}</span>
      </div>
    );
  }
  // eslint-disable-next-line @next/next/no-img-element
  return <img src={image} alt={name} loading="lazy" onError={() => setFailed(true)} className={className} />;
}
