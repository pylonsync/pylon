"use client";

import * as React from "react";
import { InfoIcon, Trash2Icon } from "lucide-react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogMedia,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import {
  Drawer,
  DrawerClose,
  DrawerContent,
  DrawerDescription,
  DrawerFooter,
  DrawerHeader,
  DrawerTitle,
  DrawerTrigger,
} from "@/components/ui/drawer";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { HoverCard, HoverCardContent, HoverCardTrigger } from "@/components/ui/hover-card";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverDescription,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  Sheet,
  SheetClose,
  SheetContent,
  SheetDescription,
  SheetFooter,
  SheetHeader,
  SheetTitle,
  SheetTrigger,
} from "@/components/ui/sheet";
import { Textarea } from "@/components/ui/textarea";
import { toast } from "@/components/ui/toast";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { Example, Showcase } from "../showcase";

const SHEET_SIDES = ["top", "right", "bottom", "left"] as const;

/** Layers that open above the page from a trigger. */
export function OverlayShowcases() {
  return (
    <>
      <Showcase
        id="dialog"
        title="Dialog"
        source="components/ui/dialog.tsx"
        description="Use a dialog to create or edit a record with up to about six fields."
      >
        <Example label="With a form">
          <Dialog>
            <DialogTrigger render={<Button variant="outline" />}>New contact</DialogTrigger>
            <DialogContent className="sm:max-w-md">
              <DialogHeader>
                <DialogTitle>New contact</DialogTitle>
                <DialogDescription>The contact is added to Northwind Traders.</DialogDescription>
              </DialogHeader>
              <FieldGroup>
                <Field>
                  <FieldLabel htmlFor="showcase-contact-name">Name</FieldLabel>
                  <Input id="showcase-contact-name" defaultValue="Priya Raman" />
                </Field>
                <Field>
                  <FieldLabel htmlFor="showcase-contact-email">Email</FieldLabel>
                  <Input id="showcase-contact-email" type="email" placeholder="name@company.com" />
                </Field>
              </FieldGroup>
              <DialogFooter>
                <DialogClose render={<Button variant="outline" />}>Cancel</DialogClose>
                <DialogClose render={<Button />}>Add the contact</DialogClose>
              </DialogFooter>
            </DialogContent>
          </Dialog>
        </Example>
      </Showcase>

      <Showcase
        id="alert-dialog"
        title="Alert dialog"
        source="components/ui/alert-dialog.tsx"
        description="Use an alert dialog to confirm an action that cannot be undone. Do not use window.confirm."
      >
        <Example label="Default and small">
          <DeleteInvoice />
          <RemoveMember />
        </Example>
      </Showcase>

      <Showcase
        id="sheet"
        title="Sheet"
        source="components/ui/sheet.tsx"
        description="Use a sheet to edit a record next to a list, or for a form that is too long for a dialog."
      >
        <Example label="Sides">
          {SHEET_SIDES.map((side) => (
            <Sheet key={side}>
              <SheetTrigger render={<Button variant="outline" className="capitalize" />}>
                {side}
              </SheetTrigger>
              <SheetContent side={side}>
                <SheetHeader>
                  <SheetTitle>Edit the deal</SheetTitle>
                  <SheetDescription>Changes save when you select Save.</SheetDescription>
                </SheetHeader>
                <FieldGroup className="px-4">
                  <Field>
                    <FieldLabel htmlFor={`showcase-deal-${side}`}>Deal name</FieldLabel>
                    <Input id={`showcase-deal-${side}`} defaultValue="Acme renewal 2027" />
                  </Field>
                  <Field>
                    <FieldLabel htmlFor={`showcase-deal-notes-${side}`}>Notes</FieldLabel>
                    <Textarea id={`showcase-deal-notes-${side}`} defaultValue="Wants a 3-year term." />
                  </Field>
                </FieldGroup>
                <SheetFooter>
                  <SheetClose render={<Button />}>Save</SheetClose>
                  <SheetClose render={<Button variant="outline" />}>Cancel</SheetClose>
                </SheetFooter>
              </SheetContent>
            </Sheet>
          ))}
        </Example>
      </Showcase>

      <Showcase
        id="drawer"
        title="Drawer"
        source="components/ui/drawer.tsx"
        description="Use a drawer for an action sheet on a phone. The user can swipe it closed."
      >
        <Example label="From the bottom and from the right">
          <Drawer showSwipeHandle>
            <DrawerTrigger render={<Button variant="outline" />}>Invoice actions</DrawerTrigger>
            <DrawerContent>
              <DrawerHeader>
                <DrawerTitle>Invoice INV-1042</DrawerTitle>
                <DrawerDescription>Northwind Traders, $4,250.00, due Jan 15.</DrawerDescription>
              </DrawerHeader>
              <DrawerFooter>
                <Button>Send a reminder</Button>
                <Button variant="outline">Download the PDF</Button>
                <DrawerClose render={<Button variant="ghost" />}>Cancel</DrawerClose>
              </DrawerFooter>
            </DrawerContent>
          </Drawer>
          <Drawer swipeDirection="right">
            <DrawerTrigger render={<Button variant="outline" />}>Activity</DrawerTrigger>
            <DrawerContent>
              <DrawerHeader>
                <DrawerTitle>Activity</DrawerTitle>
                <DrawerDescription>The last changes to this account.</DrawerDescription>
              </DrawerHeader>
              <ul className="flex flex-col gap-3 px-4 text-sm">
                <li>Priya Raman moved the deal to Proposal.</li>
                <li>Marcus Chen sent invoice INV-1042.</li>
                <li>Dana Whitfield added a note.</li>
              </ul>
              <DrawerFooter>
                <DrawerClose render={<Button variant="outline" />}>Close</DrawerClose>
              </DrawerFooter>
            </DrawerContent>
          </Drawer>
        </Example>
      </Showcase>

      <Showcase
        id="popover"
        title="Popover"
        source="components/ui/popover.tsx"
        description="Use a popover for a small form or for details that open from a button."
      >
        <Example label="With a form">
          <Popover>
            <PopoverTrigger render={<Button variant="outline" />}>Set a budget</PopoverTrigger>
            <PopoverContent className="w-72" align="start">
              <PopoverHeader>
                <PopoverTitle>Monthly budget</PopoverTitle>
                <PopoverDescription>Alerts go out at 80 percent of the budget.</PopoverDescription>
              </PopoverHeader>
              <Field>
                <FieldLabel htmlFor="showcase-budget">Amount in USD</FieldLabel>
                <Input id="showcase-budget" type="number" defaultValue="5000" />
              </Field>
            </PopoverContent>
          </Popover>
        </Example>
      </Showcase>

      <Showcase
        id="hover-card"
        title="Hover card"
        source="components/ui/hover-card.tsx"
        description="Use a hover card to preview a linked record. Do not put the only copy of information in it."
      >
        <Example label="On a link">
          <HoverCard>
            <HoverCardTrigger render={<a href="#hover-card" className="text-sm font-medium underline underline-offset-4" />}>
              Priya Raman
            </HoverCardTrigger>
            <HoverCardContent className="w-72">
              <div className="flex gap-3">
                <Avatar>
                  <AvatarFallback>PR</AvatarFallback>
                </Avatar>
                <div className="flex flex-col gap-1 text-sm">
                  <span className="font-medium">Priya Raman</span>
                  <span className="text-muted-foreground">Head of Finance, Northwind Traders</span>
                  <span className="text-xs text-muted-foreground">Customer since March 2024</span>
                </div>
              </div>
            </HoverCardContent>
          </HoverCard>
        </Example>
      </Showcase>

      <Showcase
        id="tooltip"
        title="Tooltip"
        source="components/ui/tooltip.tsx"
        description="Use a tooltip to name an icon button. Keep the text to a few words."
      >
        <Example label="Sides">
          {(["top", "right", "bottom", "left"] as const).map((side) => (
            <Tooltip key={side}>
              <TooltipTrigger render={<Button variant="outline" size="icon" aria-label={`Details, ${side}`} />}>
                <InfoIcon />
              </TooltipTrigger>
              <TooltipContent side={side}>Shows on the {side}</TooltipContent>
            </Tooltip>
          ))}
        </Example>
      </Showcase>
    </>
  );
}

/** An alert dialog whose action closes it and reports the result. */
function DeleteInvoice() {
  const [open, setOpen] = React.useState(false);
  return (
    <AlertDialog open={open} onOpenChange={setOpen}>
      <AlertDialogTrigger render={<Button variant="destructive" />}>Delete the invoice</AlertDialogTrigger>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>Delete invoice INV-1042?</AlertDialogTitle>
          <AlertDialogDescription>
            The invoice and its payment history are deleted. You cannot undo this action.
          </AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction
            variant="destructive"
            onClick={() => {
              setOpen(false);
              toast.success("Invoice INV-1042 is deleted.");
            }}
          >
            Delete
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

function RemoveMember() {
  const [open, setOpen] = React.useState(false);
  return (
    <AlertDialog open={open} onOpenChange={setOpen}>
      <AlertDialogTrigger render={<Button variant="outline" />}>Remove a member</AlertDialogTrigger>
      <AlertDialogContent size="sm">
        <AlertDialogHeader>
          <AlertDialogMedia>
            <Trash2Icon />
          </AlertDialogMedia>
          <AlertDialogTitle>Remove Marcus Chen?</AlertDialogTitle>
          <AlertDialogDescription>He loses access to this workspace.</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>Cancel</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={() => setOpen(false)}>
            Remove
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}
