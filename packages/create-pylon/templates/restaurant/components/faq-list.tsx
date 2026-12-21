"use client";

import { Accordion, AccordionContent, AccordionItem, AccordionTrigger } from "@/components/ui/accordion";
import type { Faq } from "@/lib/site.config";

/** The questions from the site config. One answer opens at a time. */
export function FaqList({ items }: { items: Faq[] }) {
  return (
    <Accordion className="max-w-3xl border-y">
      {items.map((item) => (
        <AccordionItem key={item.q} value={item.q}>
          <AccordionTrigger className="py-5 text-base hover:no-underline">{item.q}</AccordionTrigger>
          <AccordionContent className="max-w-2xl pb-5 text-[14.5px] leading-relaxed text-muted-foreground">
            {item.a}
          </AccordionContent>
        </AccordionItem>
      ))}
    </Accordion>
  );
}
