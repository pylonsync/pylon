"use client";

import { Accordion, AccordionContent, AccordionItem, AccordionTrigger } from "@/components/ui/accordion";
import type { Faq } from "@/lib/site.config";

/**
 * The questions from the site config. One answer opens at a time. The closed
 * answers stay in the server HTML, hidden until a find-in-page match opens them.
 */
export function FaqList({ items }: { items: Faq[] }) {
  return (
    <Accordion hiddenUntilFound className="border-y border-ink">
      {items.map((item) => (
        <AccordionItem key={item.q} value={item.q} className="border-ink not-last:border-b">
          <AccordionTrigger className="py-5 text-base hover:no-underline">{item.q}</AccordionTrigger>
          <AccordionContent className="max-w-2xl pb-5 text-[14.5px] leading-relaxed text-muted-foreground">
            {item.a}
          </AccordionContent>
        </AccordionItem>
      ))}
    </Accordion>
  );
}
