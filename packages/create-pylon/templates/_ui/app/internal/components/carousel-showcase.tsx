"use client";

import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import {
  Carousel,
  CarouselContent,
  CarouselItem,
  CarouselNext,
  CarouselPrevious,
} from "@/components/ui/carousel";
import { Showcase } from "../showcase";

const PLANS = [
  { name: "Free", price: "$0", detail: "1 seat and 100 contacts." },
  { name: "Pro", price: "$25", detail: "5 seats and 10,000 contacts." },
  { name: "Team", price: "$99", detail: "25 seats and unlimited contacts." },
  { name: "Enterprise", price: "Custom", detail: "SSO, audit logs and a contract." },
];

/** Slides that scroll sideways, with buttons and swipe. */
export function CarouselShowcase() {
  return (
    <Showcase
      id="carousel"
      title="Carousel"
      source="components/ui/carousel.tsx"
      description="Use a carousel for a row of cards that does not fit the width, such as plans or photos."
    >
      <div className="px-12">
        <Carousel aria-label="Plans">
          <CarouselContent>
            {PLANS.map((plan) => (
              <CarouselItem key={plan.name} className="basis-full sm:basis-1/2">
                <Card>
                  <CardHeader>
                    <CardTitle>{plan.name}</CardTitle>
                    <CardDescription>{plan.detail}</CardDescription>
                  </CardHeader>
                  <CardContent>
                    <span className="text-2xl font-semibold tabular-nums">{plan.price}</span>
                    {plan.price.startsWith("$") ? (
                      <span className="text-sm text-muted-foreground"> a month</span>
                    ) : null}
                  </CardContent>
                </Card>
              </CarouselItem>
            ))}
          </CarouselContent>
          <CarouselPrevious />
          <CarouselNext />
        </Carousel>
      </div>
    </Showcase>
  );
}
