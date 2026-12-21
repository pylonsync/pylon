"use client";

import { MoreHorizontal, UserMinus } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { ASSIGNABLE_ROLES, roleLabel } from "@/lib/workspace";

/** The menu on a member row: change the role, or remove the member. */
export function MemberActions({
  name,
  role,
  onRoleChange,
  onRemove,
}: {
  name: string;
  role: string;
  onRoleChange: (role: string) => void;
  /** Opens the confirm dialog. */
  onRemove: () => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger render={<Button variant="ghost" size="icon-sm" aria-label={`Actions for ${name}`} />}>
        <MoreHorizontal />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-44">
        <DropdownMenuGroup>
          <DropdownMenuLabel>Role</DropdownMenuLabel>
          <DropdownMenuRadioGroup value={role} onValueChange={(value) => onRoleChange(String(value))}>
            {ASSIGNABLE_ROLES.map((r) => (
              <DropdownMenuRadioItem key={r} value={r} closeOnSelect>
                {roleLabel(r)}
              </DropdownMenuRadioItem>
            ))}
          </DropdownMenuRadioGroup>
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuItem variant="destructive" onSelect={onRemove}>
          <UserMinus />
          Remove from workspace
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
