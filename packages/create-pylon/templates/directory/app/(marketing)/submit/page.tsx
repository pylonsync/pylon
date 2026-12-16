import type { Metadata } from "@pylonsync/react";
import { WRAP } from "@/components/marketing";
import { SubmitIsland } from "./submit-island";
import { siteConfig } from "@/lib/site.config";

export const metadata: Metadata = {
  title: `Submit a tool, ${siteConfig.brand.name}`,
  description: siteConfig.submit.subcopy,
};

// `app/submit/page.tsx` → `/submit`. A server-rendered shell; the form is a
// client island that calls the public submitListing mutation. Submissions go
// to the owner's review queue (the deny-all Submission table), not the public
// directory, until the owner approves them.
export default function SubmitPage() {
  const { submit } = siteConfig;
  return (
    <div className={`${WRAP} pt-8 pb-20`}>
      <div className="max-w-xl">
        <h1 className="text-2xl leading-tight font-semibold tracking-tight">{submit.headline}</h1>
        <p className="mt-1 text-sm leading-relaxed text-muted-foreground">{submit.subcopy}</p>
        <div className="mt-8">
          <SubmitIsland />
        </div>
      </div>
    </div>
  );
}
