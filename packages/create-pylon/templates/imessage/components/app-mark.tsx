import { MessageCircle } from "lucide-react";
import { cn } from "@/lib/utils";

/** The app icon: a white speech bubble on the iMessage blue. */
export function AppMark({ className }: { className?: string }) {
  return (
    <span
      aria-hidden
      className={cn(
        "flex shrink-0 items-center justify-center bg-gradient-to-b from-[#5ac8fa] to-bubble-out text-white shadow-[inset_0_1px_0_rgb(255_255_255/0.35)]",
        className,
      )}
    >
      <MessageCircle className="size-[55%] fill-white" strokeWidth={1.5} />
    </span>
  );
}
