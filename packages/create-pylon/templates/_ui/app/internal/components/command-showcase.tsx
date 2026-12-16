"use client";

import * as React from "react";
import {
  BarChart3Icon,
  BuildingIcon,
  FileTextIcon,
  PlusIcon,
  SettingsIcon,
  UserIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Command,
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandSeparator,
  CommandShortcut,
} from "@/components/ui/command";
import { Kbd, KbdGroup } from "@/components/ui/kbd";
import { Example, Showcase } from "../showcase";

/** The command list, inline and in a dialog on ⌘J. */
export function CommandShowcase() {
  const [open, setOpen] = React.useState(false);

  // This page uses ⌘J so that it does not take ⌘K from the app.
  React.useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "j" && (event.metaKey || event.ctrlKey)) {
        event.preventDefault();
        setOpen((value) => !value);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  return (
    <Showcase
      id="command"
      title="Command"
      source="components/ui/command.tsx"
      description="Use a command dialog to search across the app. Open it with ⌘K in the app."
    >
      <Example label="Dialog">
        <Button variant="outline" onClick={() => setOpen(true)}>
          Search
          <KbdGroup className="ml-2">
            <Kbd>⌘</Kbd>
            <Kbd>J</Kbd>
          </KbdGroup>
        </Button>
        <CommandDialog
          open={open}
          onOpenChange={setOpen}
          title="Search"
          description="Search for a record or a command."
        >
          <Command>
            <CommandInput placeholder="Search customers, deals and commands" />
            <CommandItems onSelect={() => setOpen(false)} />
          </Command>
        </CommandDialog>
      </Example>
      <Example label="Inline">
        <Command className="w-full max-w-md rounded-lg border">
          <CommandInput placeholder="Type a command" />
          <CommandItems />
        </Command>
      </Example>
    </Showcase>
  );
}

function CommandItems({ onSelect }: { onSelect?: () => void }) {
  return (
    <CommandList>
      <CommandEmpty>No result matches.</CommandEmpty>
      <CommandGroup heading="Customers">
        <CommandItem onSelect={onSelect}>
          <BuildingIcon />
          Northwind Traders
        </CommandItem>
        <CommandItem onSelect={onSelect}>
          <BuildingIcon />
          Acme Corporation
        </CommandItem>
        <CommandItem onSelect={onSelect}>
          <UserIcon />
          Priya Raman
        </CommandItem>
      </CommandGroup>
      <CommandSeparator />
      <CommandGroup heading="Commands">
        <CommandItem onSelect={onSelect}>
          <PlusIcon />
          New deal
          <CommandShortcut>⌘N</CommandShortcut>
        </CommandItem>
        <CommandItem onSelect={onSelect}>
          <FileTextIcon />
          New invoice
        </CommandItem>
        <CommandItem onSelect={onSelect}>
          <BarChart3Icon />
          Open the reports
        </CommandItem>
        <CommandItem onSelect={onSelect}>
          <SettingsIcon />
          Settings
          <CommandShortcut>⌘,</CommandShortcut>
        </CommandItem>
      </CommandGroup>
    </CommandList>
  );
}
