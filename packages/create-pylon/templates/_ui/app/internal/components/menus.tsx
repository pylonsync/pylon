"use client";

import * as React from "react";
import {
  ArchiveIcon,
  CopyIcon,
  FileTextIcon,
  MoreHorizontalIcon,
  PencilIcon,
  Trash2Icon,
  UserIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  ContextMenu,
  ContextMenuCheckboxItem,
  ContextMenuContent,
  ContextMenuGroup,
  ContextMenuItem,
  ContextMenuLabel,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuSub,
  ContextMenuSubContent,
  ContextMenuSubTrigger,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuShortcut,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import {
  Menubar,
  MenubarCheckboxItem,
  MenubarContent,
  MenubarGroup,
  MenubarItem,
  MenubarMenu,
  MenubarRadioGroup,
  MenubarRadioItem,
  MenubarSeparator,
  MenubarShortcut,
  MenubarTrigger,
} from "@/components/ui/menubar";
import { Example, Showcase } from "../showcase";
import { CommandShowcase } from "./command-showcase";
import { NavigationMenuShowcase } from "./navigation-menu-showcase";

/** Menus of actions and commands. */
export function MenuShowcases() {
  return (
    <>
      <Showcase
        id="dropdown-menu"
        title="Dropdown menu"
        source="components/ui/dropdown-menu.tsx"
        description="Use a dropdown menu for the actions on a row or a card. Open it from an icon button."
      >
        <Example label="Row actions">
          <RowActions />
        </Example>
      </Showcase>

      <Showcase
        id="context-menu"
        title="Context menu"
        source="components/ui/context-menu.tsx"
        description="Use a context menu for extra actions on an area. Also put each action somewhere visible."
      >
        <ContextMenu>
          <ContextMenuTrigger className="flex h-32 w-full items-center justify-center rounded-lg border border-dashed px-4 text-center text-sm text-muted-foreground">
            Right-click here. On a phone, touch and hold.
          </ContextMenuTrigger>
          <ContextMenuContent className="w-56">
            <ContextMenuGroup>
              <ContextMenuLabel>Deal</ContextMenuLabel>
              <ContextMenuItem>
                <PencilIcon />
                Rename
                <ContextMenuShortcut>⌘R</ContextMenuShortcut>
              </ContextMenuItem>
              <ContextMenuItem>
                <CopyIcon />
                Duplicate
              </ContextMenuItem>
              <ContextMenuSub>
                <ContextMenuSubTrigger>Move to stage</ContextMenuSubTrigger>
                <ContextMenuSubContent>
                  <ContextMenuItem>Qualified</ContextMenuItem>
                  <ContextMenuItem>Proposal</ContextMenuItem>
                  <ContextMenuItem>Won</ContextMenuItem>
                </ContextMenuSubContent>
              </ContextMenuSub>
            </ContextMenuGroup>
            <ContextMenuSeparator />
            <ContextMenuCheckboxItem defaultChecked>Pin to the top</ContextMenuCheckboxItem>
            <ContextMenuSeparator />
            <ContextMenuItem variant="destructive">
              <Trash2Icon />
              Delete
            </ContextMenuItem>
          </ContextMenuContent>
        </ContextMenu>
      </Showcase>

      <Showcase
        id="menubar"
        title="Menubar"
        source="components/ui/menubar.tsx"
        description="Use a menubar for the commands of an editor, like a desktop app."
      >
        <Menubar>
          <MenubarMenu>
            <MenubarTrigger>File</MenubarTrigger>
            <MenubarContent>
              <MenubarGroup>
                <MenubarItem>
                  New report
                  <MenubarShortcut>⌘N</MenubarShortcut>
                </MenubarItem>
                <MenubarItem>Duplicate</MenubarItem>
              </MenubarGroup>
              <MenubarSeparator />
              <MenubarItem>
                Export as CSV
                <MenubarShortcut>⌘E</MenubarShortcut>
              </MenubarItem>
            </MenubarContent>
          </MenubarMenu>
          <MenubarMenu>
            <MenubarTrigger>Edit</MenubarTrigger>
            <MenubarContent>
              <MenubarItem>
                Undo
                <MenubarShortcut>⌘Z</MenubarShortcut>
              </MenubarItem>
              <MenubarItem disabled>Redo</MenubarItem>
            </MenubarContent>
          </MenubarMenu>
          <MenubarMenu>
            <MenubarTrigger>View</MenubarTrigger>
            <MenubarContent>
              <MenubarCheckboxItem defaultChecked>Show totals</MenubarCheckboxItem>
              <MenubarCheckboxItem>Show archived</MenubarCheckboxItem>
              <MenubarSeparator />
              <MenubarRadioGroup defaultValue="month">
                <MenubarRadioItem value="week">By week</MenubarRadioItem>
                <MenubarRadioItem value="month">By month</MenubarRadioItem>
                <MenubarRadioItem value="quarter">By quarter</MenubarRadioItem>
              </MenubarRadioGroup>
            </MenubarContent>
          </MenubarMenu>
        </Menubar>
      </Showcase>

      <CommandShowcase />
      <NavigationMenuShowcase />
    </>
  );
}

function RowActions() {
  const [showArchived, setShowArchived] = React.useState(false);
  const [owner, setOwner] = React.useState("priya");
  return (
    <DropdownMenu>
      <DropdownMenuTrigger render={<Button variant="ghost" size="icon" aria-label="Deal actions" />}>
        <MoreHorizontalIcon />
      </DropdownMenuTrigger>
      <DropdownMenuContent className="w-56">
        <DropdownMenuGroup>
          <DropdownMenuLabel>Acme renewal 2027</DropdownMenuLabel>
          <DropdownMenuItem>
            <PencilIcon />
            Edit
            <DropdownMenuShortcut>⌘E</DropdownMenuShortcut>
          </DropdownMenuItem>
          <DropdownMenuItem>
            <FileTextIcon />
            Create an invoice
          </DropdownMenuItem>
          <DropdownMenuSub>
            <DropdownMenuSubTrigger>
              <UserIcon />
              Owner
            </DropdownMenuSubTrigger>
            <DropdownMenuSubContent>
              <DropdownMenuRadioGroup value={owner} onValueChange={setOwner}>
                <DropdownMenuRadioItem value="priya">Priya Raman</DropdownMenuRadioItem>
                <DropdownMenuRadioItem value="marcus">Marcus Chen</DropdownMenuRadioItem>
                <DropdownMenuRadioItem value="dana">Dana Whitfield</DropdownMenuRadioItem>
              </DropdownMenuRadioGroup>
            </DropdownMenuSubContent>
          </DropdownMenuSub>
        </DropdownMenuGroup>
        <DropdownMenuSeparator />
        <DropdownMenuCheckboxItem checked={showArchived} onCheckedChange={setShowArchived}>
          Show archived notes
        </DropdownMenuCheckboxItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem>
          <ArchiveIcon />
          Archive
        </DropdownMenuItem>
        <DropdownMenuItem variant="destructive">
          <Trash2Icon />
          Delete
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
