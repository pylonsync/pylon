import type { ReactNode } from "react";

/** The heading and the line under it on each auth page. */
export function AuthHeading({ title, children }: { title: string; children?: ReactNode }) {
  return (
    <div className="mt-10 mb-6">
      <h1 className="text-[26px] font-semibold tracking-tight">{title}</h1>
      {children ? <p className="mt-1 text-sm text-muted-foreground">{children}</p> : null}
    </div>
  );
}
