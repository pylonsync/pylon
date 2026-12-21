"use client";

import { useEffect, useState, type ReactNode } from "react";
import { callFn, usePathname, useRouter } from "@pylonsync/react";
import { SidebarInset, SidebarProvider } from "@/components/ui/sidebar";
import { Toaster, toast } from "@/components/ui/toast";
import { AppSidebar } from "@/components/social/app-sidebar";
import { CreatePostDialog, type NewPost } from "@/components/social/create-post-dialog";
import { MobileBars } from "@/components/social/mobile-bars";
import { PostDialogsProvider } from "@/components/social/post-dialogs";
import type { Profile } from "@/lib/social";
import { SITE } from "@/lib/site";
import { SocialGate } from "./session";
import { uploadPublicPhoto, useDeleteTarget, useSocial } from "./social-data";
import { reportFailure } from "@/lib/report-failure";

const WIDE = "(min-width: 1280px)";

/**
 * The frame around every page: the sidebar (md and up), the phone bars, the
 * new-post dialog, and the toasts. The sidebar shows labels from xl up.
 */
export function AppShell({ children }: { children: ReactNode }) {
  const pathname = usePathname();
  const router = useRouter();
  const wide = useMediaQuery(WIDE);
  const [creating, setCreating] = useState(false);
  const deleteTarget = useDeleteTarget();

  function share(post: NewPost) {
    return reportFailure("The post was not shared", async () => {
      const imageUrl = await uploadPublicPhoto(post.file);
      const out = await callFn<{ id: string }>("createPost", { imageUrl, caption: post.caption, shape: post.shape });
      toast("Post shared");
      router.push(`/p/${out.id}`);
    });
  }

  const nav = (profile: Profile | null, onCreate?: () => void) => (
    <>
      <AppSidebar appName={SITE.name} pathname={pathname} profile={profile} onCreate={onCreate} />
      <MobileBars appName={SITE.name} pathname={pathname} profile={profile} onCreate={onCreate} />
    </>
  );

  return (
    <SidebarProvider open={wide} onOpenChange={() => {}}>
      <PostDialogsProvider onDelete={deleteTarget}>
        <SocialGate fallback={nav(null)}>
          <LiveNav render={(profile) => nav(profile, () => setCreating(true))} />
          <CreatePostDialog open={creating} onOpenChange={setCreating} onShare={share} />
        </SocialGate>
        <SidebarInset className="min-w-0 pt-12 pb-14 md:pt-0 md:pb-0">{children}</SidebarInset>
      </PostDialogsProvider>
      <Toaster />
    </SidebarProvider>
  );
}

function LiveNav({ render }: { render: (profile: Profile | null) => ReactNode }) {
  const social = useSocial();
  return <>{render(social.myProfile)}</>;
}

/** True while the media query matches. False on the server. */
function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState(false);
  useEffect(() => {
    const list = window.matchMedia(query);
    const update = () => setMatches(list.matches);
    update();
    list.addEventListener("change", update);
    return () => list.removeEventListener("change", update);
  }, [query]);
  return matches;
}
