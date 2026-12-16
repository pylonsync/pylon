"use client";

import { ChevronsUpDownIcon } from "lucide-react";
import {
  Accordion,
  AccordionContent,
  AccordionItem,
  AccordionTrigger,
} from "@/components/ui/accordion";
import { AspectRatio } from "@/components/ui/aspect-ratio";
import { Button } from "@/components/ui/button";
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible";
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable";
import { ScrollArea, ScrollBar } from "@/components/ui/scroll-area";
import { Separator } from "@/components/ui/separator";
import { Example, Showcase } from "../showcase";

const FAQ = [
  {
    value: "billing",
    question: "When is my card charged?",
    answer: "The card is charged on the first day of each billing period.",
  },
  {
    value: "seats",
    question: "Can I add seats in the middle of a month?",
    answer: "Yes. The next invoice includes a prorated charge for each new seat.",
  },
  {
    value: "export",
    question: "How do I export my data?",
    answer: "Open Settings, then Data, and select Export. The file is a CSV.",
  },
];

const ACTIVITY = Array.from({ length: 20 }, (_, index) => `INV-${1060 - index}`);

const STAGES = ["Lead", "Qualified", "Proposal", "Negotiation", "Won", "Lost", "On hold"];

/** Components that arrange other content. */
export function StructureShowcases() {
  return (
    <>
      <Showcase
        id="accordion"
        title="Accordion"
        source="components/ui/accordion.tsx"
        description="Use an accordion for a list of sections where the user reads one at a time, such as questions."
      >
        <Accordion defaultValue={["billing"]} className="w-full max-w-md">
          {FAQ.map((item) => (
            <AccordionItem key={item.value} value={item.value}>
              <AccordionTrigger>{item.question}</AccordionTrigger>
              <AccordionContent>{item.answer}</AccordionContent>
            </AccordionItem>
          ))}
        </Accordion>
      </Showcase>

      <Showcase
        id="collapsible"
        title="Collapsible"
        source="components/ui/collapsible.tsx"
        description="Use a collapsible to hide details that most users do not need."
      >
        <Collapsible className="flex w-full max-w-sm flex-col gap-2">
          <div className="flex items-center justify-between gap-4">
            <span className="text-sm font-medium">3 line items</span>
            <CollapsibleTrigger render={<Button variant="ghost" size="icon-sm" aria-label="Show the line items" />}>
              <ChevronsUpDownIcon />
            </CollapsibleTrigger>
          </div>
          <div className="rounded-md border px-3 py-2 text-sm">Annual license, $3,600.00</div>
          <CollapsibleContent className="flex flex-col gap-2">
            <div className="rounded-md border px-3 py-2 text-sm">Onboarding, $500.00</div>
            <div className="rounded-md border px-3 py-2 text-sm">Extra seats, $150.00</div>
          </CollapsibleContent>
        </Collapsible>
      </Showcase>

      <Showcase
        id="separator"
        title="Separator"
        source="components/ui/separator.tsx"
        description="Use a separator to divide groups of content in a menu, a toolbar or a card."
      >
        <Example label="Horizontal">
          <div className="flex w-full max-w-sm flex-col gap-3 text-sm">
            <span className="font-medium">Northwind Traders</span>
            <Separator />
            <span className="text-muted-foreground">12 contacts, 3 open deals</span>
          </div>
        </Example>
        <Example label="Vertical">
          <div className="flex h-5 items-center gap-3 text-sm">
            <span>Deals</span>
            <Separator orientation="vertical" />
            <span>Invoices</span>
            <Separator orientation="vertical" />
            <span>Notes</span>
          </div>
        </Example>
      </Showcase>

      <Showcase
        id="scroll-area"
        title="Scroll area"
        source="components/ui/scroll-area.tsx"
        description="Use a scroll area for a panel with a fixed size and content that can be longer."
      >
        <Example label="Vertical">
          <ScrollArea className="h-48 w-48 rounded-md border">
            <div className="flex flex-col p-3 text-sm">
              <span className="pb-2 font-medium">Recent invoices</span>
              {ACTIVITY.map((invoice) => (
                <div key={invoice}>
                  <span className="block py-1.5">{invoice}</span>
                  <Separator />
                </div>
              ))}
            </div>
          </ScrollArea>
        </Example>
        <Example label="Horizontal">
          <ScrollArea className="w-full max-w-sm rounded-md border">
            <div className="flex w-max gap-3 p-3">
              {STAGES.map((stage) => (
                <div key={stage} className="flex h-20 w-32 items-end rounded-md bg-muted p-2 text-sm">
                  {stage}
                </div>
              ))}
            </div>
            <ScrollBar orientation="horizontal" />
          </ScrollArea>
        </Example>
      </Showcase>

      <Showcase
        id="resizable"
        title="Resizable"
        source="components/ui/resizable.tsx"
        description="Use resizable panels when the user sets the size of a list and its detail."
      >
        <ResizablePanelGroup className="min-h-48 rounded-lg border">
          <ResizablePanel defaultSize="35%" minSize="20%">
            <div className="flex h-full items-center justify-center p-4 text-sm">Deals</div>
          </ResizablePanel>
          <ResizableHandle withHandle />
          <ResizablePanel defaultSize="65%">
            <ResizablePanelGroup orientation="vertical">
              <ResizablePanel defaultSize="50%">
                <div className="flex h-full items-center justify-center p-4 text-sm">Details</div>
              </ResizablePanel>
              <ResizableHandle />
              <ResizablePanel defaultSize="50%">
                <div className="flex h-full items-center justify-center p-4 text-sm">Activity</div>
              </ResizablePanel>
            </ResizablePanelGroup>
          </ResizablePanel>
        </ResizablePanelGroup>
      </Showcase>

      <Showcase
        id="aspect-ratio"
        title="Aspect ratio"
        source="components/ui/aspect-ratio.tsx"
        description="Use an aspect ratio to keep the shape of an image or a video at every width."
      >
        <div className="w-full max-w-sm">
          <AspectRatio ratio={16 / 9} className="overflow-hidden rounded-lg bg-muted">
            <div className="flex size-full items-center justify-center text-sm text-muted-foreground">
              16:9
            </div>
          </AspectRatio>
        </div>
      </Showcase>
    </>
  );
}
