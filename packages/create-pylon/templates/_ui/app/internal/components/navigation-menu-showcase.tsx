"use client";

import {
  NavigationMenu,
  NavigationMenuContent,
  NavigationMenuItem,
  NavigationMenuLink,
  NavigationMenuList,
  NavigationMenuTrigger,
  navigationMenuTriggerStyle,
} from "@/components/ui/navigation-menu";
import { Showcase } from "../showcase";

const PRODUCT_LINKS = [
  { title: "Pipeline", description: "Track each deal from lead to close." },
  { title: "Invoices", description: "Send invoices and record payments." },
  { title: "Reports", description: "See revenue by month and by owner." },
];

const RESOURCE_LINKS = [
  { title: "Help center", description: "Read the guides for each feature." },
  { title: "Changelog", description: "See what changed in each release." },
];

/** Site navigation with panels of links. */
export function NavigationMenuShowcase() {
  return (
    <Showcase
      id="navigation-menu"
      title="Navigation menu"
      source="components/ui/navigation-menu.tsx"
      description="Use a navigation menu for the top links of a marketing site. Use the sidebar in the app."
    >
      <NavigationMenu>
        <NavigationMenuList>
          <NavigationMenuItem>
            <NavigationMenuTrigger>Product</NavigationMenuTrigger>
            <NavigationMenuContent>
              <LinkList links={PRODUCT_LINKS} />
            </NavigationMenuContent>
          </NavigationMenuItem>
          <NavigationMenuItem>
            <NavigationMenuTrigger>Resources</NavigationMenuTrigger>
            <NavigationMenuContent>
              <LinkList links={RESOURCE_LINKS} />
            </NavigationMenuContent>
          </NavigationMenuItem>
          <NavigationMenuItem>
            <NavigationMenuLink href="#navigation-menu" className={navigationMenuTriggerStyle()}>
              Pricing
            </NavigationMenuLink>
          </NavigationMenuItem>
        </NavigationMenuList>
      </NavigationMenu>
    </Showcase>
  );
}

function LinkList({ links }: { links: { title: string; description: string }[] }) {
  return (
    <ul className="grid w-72 gap-1 sm:w-96">
      {links.map((link) => (
        <li key={link.title}>
          <NavigationMenuLink href="#navigation-menu" className="flex-col items-start gap-1">
            <span className="text-sm font-medium">{link.title}</span>
            <span className="text-sm text-muted-foreground">{link.description}</span>
          </NavigationMenuLink>
        </li>
      ))}
    </ul>
  );
}
