"use client";

import { MoreHorizontal, ShieldCheck, ShieldMinus, UserMinus } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import type { Role } from "@/lib/team";

/**
 * The menu on a member row. Each item asks the parent to confirm; the parent
 * holds the confirm dialog, so it stays open when the row re-renders.
 */
export function MemberActions({
  name,
  role,
  canChangeRole,
  canRemove,
  onChangeRole,
  onRemove,
}: {
  name: string;
  role: Role;
  canChangeRole: boolean;
  canRemove: boolean;
  onChangeRole: (role: Role) => void;
  onRemove: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${name}`} />}
      >
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        {role === "member" ? (
          <DropdownMenuItem disabled={!canChangeRole} onSelect={() => onChangeRole("admin")}>
            <ShieldCheck />
            Make admin
          </DropdownMenuItem>
        ) : (
          <DropdownMenuItem disabled={!canChangeRole} onSelect={() => onChangeRole("member")}>
            <ShieldMinus />
            Make member
          </DropdownMenuItem>
        )}
        {canRemove ? (
          <>
            <DropdownMenuSeparator />
            <DropdownMenuItem variant="destructive" onSelect={onRemove}>
              <UserMinus />
              Remove from team
            </DropdownMenuItem>
          </>
        ) : null}
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
