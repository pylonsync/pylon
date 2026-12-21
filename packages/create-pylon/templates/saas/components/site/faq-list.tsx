"use client";

import { Accordion, AccordionContent, AccordionItem, AccordionTrigger } from "@/components/ui/accordion";

/**
 * Questions and answers. Closed answers stay in the page as
 * `hidden="until-found"`, so find-in-page and search engines see them.
 */
export function FaqList({ items }: { items: { q: string; a: string }[] }) {
  return (
    <Accordion hiddenUntilFound className="border-y">
      {items.map((item) => (
        <AccordionItem key={item.q} value={item.q}>
          <AccordionTrigger className="py-5 text-[15.5px]">{item.q}</AccordionTrigger>
          <AccordionContent className="max-w-2xl pb-5 text-[14.5px] leading-relaxed text-muted-foreground">
            {item.a}
          </AccordionContent>
        </AccordionItem>
      ))}
    </Accordion>
  );
}
