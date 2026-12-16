import { type Metadata } from "@pylonsync/react";
import { SITE } from "@/lib/site";
import { ExploreGrid } from "./explore-grid";

export const metadata: Metadata = {
  title: `Explore · ${SITE.name}`,
};

// `app/(app)/explore/page.tsx` → `/explore`. Every post, newest first.
export default function ExplorePage() {
  return <ExploreGrid />;
}
