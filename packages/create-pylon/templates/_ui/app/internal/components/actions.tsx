"use client";

import {
  AlignCenterIcon,
  AlignLeftIcon,
  AlignRightIcon,
  BoldIcon,
  ChevronDownIcon,
  DownloadIcon,
  ItalicIcon,
  PlusIcon,
  StarIcon,
  Trash2Icon,
  UnderlineIcon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  ButtonGroup,
  ButtonGroupSeparator,
  ButtonGroupText,
} from "@/components/ui/button-group";
import { Kbd, KbdGroup } from "@/components/ui/kbd";
import { Spinner } from "@/components/ui/spinner";
import { Toggle } from "@/components/ui/toggle";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { Example, Showcase } from "../showcase";

/** Buttons, toggles and keyboard keys. */
export function ActionShowcases() {
  return (
    <>
      <Showcase
        id="button"
        title="Button"
        source="components/ui/button.tsx"
        description="Use a button to start an action. Use the render prop to show a link as a button."
      >
        <Example label="Variants">
          <Button>Save</Button>
          <Button variant="secondary">Export</Button>
          <Button variant="outline">Cancel</Button>
          <Button variant="ghost">Skip</Button>
          <Button variant="link">View the invoice</Button>
          <Button variant="destructive">Delete</Button>
        </Example>
        <Example label="Sizes">
          <Button size="xs">Extra small</Button>
          <Button size="sm">Small</Button>
          <Button>Default</Button>
          <Button size="lg">Large</Button>
        </Example>
        <Example label="With an icon">
          <Button>
            <PlusIcon data-icon="inline-start" />
            New deal
          </Button>
          <Button variant="outline">
            <DownloadIcon data-icon="inline-start" />
            Download CSV
          </Button>
          <Button variant="outline" size="icon" aria-label="Add to favorites">
            <StarIcon />
          </Button>
          <Button variant="ghost" size="icon-sm" aria-label="Delete the row">
            <Trash2Icon />
          </Button>
        </Example>
        <Example label="States">
          <Button disabled>Disabled</Button>
          <Button disabled>
            <Spinner data-icon="inline-start" />
            Saving
          </Button>
          <Button
            onClick={() => new Promise((resolve) => setTimeout(resolve, 1500))}
            pendingAnnouncement="Saving"
          >
            Pending for 1.5 s
          </Button>
          <Button variant="outline" render={<a href="/internal/design" />}>
            Link as a button
          </Button>
        </Example>
      </Showcase>

      <Showcase
        id="button-group"
        title="Button group"
        source="components/ui/button-group.tsx"
        description="Use a button group to join buttons that act on the same thing."
      >
        <Example label="Horizontal">
          <ButtonGroup>
            <Button variant="outline">Day</Button>
            <Button variant="outline">Week</Button>
            <Button variant="outline">Month</Button>
          </ButtonGroup>
        </Example>
        <Example label="Split button">
          <ButtonGroup>
            <Button>Send the invoice</Button>
            <ButtonGroupSeparator />
            <Button size="icon" aria-label="More send options">
              <ChevronDownIcon />
            </Button>
          </ButtonGroup>
        </Example>
        <Example label="With text">
          <ButtonGroup>
            <ButtonGroupText>Page 2 of 8</ButtonGroupText>
            <Button variant="outline">Previous</Button>
            <Button variant="outline">Next</Button>
          </ButtonGroup>
        </Example>
        <Example label="Vertical">
          <ButtonGroup orientation="vertical">
            <Button variant="outline">Move up</Button>
            <Button variant="outline">Move down</Button>
          </ButtonGroup>
        </Example>
      </Showcase>

      <Showcase
        id="toggle"
        title="Toggle"
        source="components/ui/toggle.tsx"
        description="Use a toggle for one setting that is on or off, such as bold text."
      >
        <Example label="Variants">
          <Toggle aria-label="Bold">
            <BoldIcon />
          </Toggle>
          <Toggle variant="outline" aria-label="Italic">
            <ItalicIcon />
          </Toggle>
          <Toggle variant="outline" defaultPressed>
            <StarIcon />
            Starred
          </Toggle>
        </Example>
        <Example label="Sizes">
          <Toggle size="sm" variant="outline" aria-label="Bold, small">
            <BoldIcon />
          </Toggle>
          <Toggle variant="outline" aria-label="Bold, default">
            <BoldIcon />
          </Toggle>
          <Toggle size="lg" variant="outline" aria-label="Bold, large">
            <BoldIcon />
          </Toggle>
        </Example>
        <Example label="Disabled">
          <Toggle variant="outline" disabled aria-label="Underline">
            <UnderlineIcon />
          </Toggle>
        </Example>
      </Showcase>

      <Showcase
        id="toggle-group"
        title="Toggle group"
        source="components/ui/toggle-group.tsx"
        description="Use a toggle group to pick one option, or more, from a small set of buttons."
      >
        <Example label="One value">
          <ToggleGroup variant="outline" defaultValue={["left"]}>
            <ToggleGroupItem value="left" aria-label="Align left">
              <AlignLeftIcon />
            </ToggleGroupItem>
            <ToggleGroupItem value="center" aria-label="Align center">
              <AlignCenterIcon />
            </ToggleGroupItem>
            <ToggleGroupItem value="right" aria-label="Align right">
              <AlignRightIcon />
            </ToggleGroupItem>
          </ToggleGroup>
        </Example>
        <Example label="More than one value">
          <ToggleGroup multiple defaultValue={["bold"]}>
            <ToggleGroupItem value="bold" aria-label="Bold">
              <BoldIcon />
            </ToggleGroupItem>
            <ToggleGroupItem value="italic" aria-label="Italic">
              <ItalicIcon />
            </ToggleGroupItem>
            <ToggleGroupItem value="underline" aria-label="Underline">
              <UnderlineIcon />
            </ToggleGroupItem>
          </ToggleGroup>
        </Example>
        <Example label="Joined, with text">
          <ToggleGroup variant="outline" spacing={0} defaultValue={["open"]}>
            <ToggleGroupItem value="open">Open</ToggleGroupItem>
            <ToggleGroupItem value="won">Won</ToggleGroupItem>
            <ToggleGroupItem value="lost">Lost</ToggleGroupItem>
          </ToggleGroup>
        </Example>
      </Showcase>

      <Showcase
        id="kbd"
        title="Kbd"
        source="components/ui/kbd.tsx"
        description="Use a kbd to show a key or a keyboard shortcut."
      >
        <Example label="Keys">
          <Kbd>⌘</Kbd>
          <Kbd>Shift</Kbd>
          <Kbd>Enter</Kbd>
        </Example>
        <Example label="Shortcut">
          <KbdGroup>
            <Kbd>⌘</Kbd>
            <Kbd>K</Kbd>
          </KbdGroup>
          <span className="text-sm text-muted-foreground">opens the search.</span>
        </Example>
      </Showcase>
    </>
  );
}
