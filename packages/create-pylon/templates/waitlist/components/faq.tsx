"use client";

import {
  Accordion,
  AccordionContent,
  AccordionItem,
  AccordionTrigger,
} from "@/components/ui/accordion";
import type { Faq } from "@/lib/site.config";

/**
 * The questions on the landing page. Closed answers stay in the page as
 * `hidden="until-found"`, so find-in-page and search engines see them.
 */
export function FaqList({ items }: { items: Faq[] }) {
  return (
    <Accordion hiddenUntilFound className="border-t">
      {items.map((item) => (
        <AccordionItem key={item.q} value={item.q}>
          <AccordionTrigger className="py-4 text-[15px]">{item.q}</AccordionTrigger>
          <AccordionContent className="pb-4 text-sm leading-relaxed text-muted-foreground">
            {item.a}
          </AccordionContent>
        </AccordionItem>
      ))}
    </Accordion>
  );
}
