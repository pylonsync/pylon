"use client";

import { BadgeCheckIcon, ChevronRightIcon, FileTextIcon, MoreHorizontalIcon } from "lucide-react";
import {
  Avatar,
  AvatarBadge,
  AvatarFallback,
  AvatarGroup,
  AvatarGroupCount,
  AvatarImage,
} from "@/components/ui/avatar";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardAction,
  CardContent,
  CardDescription,
  CardFooter,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Item,
  ItemActions,
  ItemContent,
  ItemDescription,
  ItemGroup,
  ItemMedia,
  ItemSeparator,
  ItemTitle,
} from "@/components/ui/item";
import {
  Table,
  TableBody,
  TableCaption,
  TableCell,
  TableFooter,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { Example, Showcase } from "../showcase";
import { CarouselShowcase } from "./carousel-showcase";
import { ChartShowcase } from "./chart-showcase";

const INVOICES = [
  { id: "INV-1042", customer: "Northwind Traders", status: "Paid", amount: "$4,250.00" },
  { id: "INV-1043", customer: "Acme Corporation", status: "Open", amount: "$1,800.00" },
  { id: "INV-1044", customer: "Contoso Health", status: "Overdue", amount: "$960.00" },
  { id: "INV-1045", customer: "Bluebird Logistics", status: "Draft", amount: "$2,400.00" },
];

// A plain image in the page, so the example needs no network request.
const AVATAR_IMAGE =
  "data:image/svg+xml," +
  encodeURIComponent(
    '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 40"><rect width="40" height="40" fill="#a1a1aa"/><circle cx="20" cy="16" r="7" fill="#f4f4f5"/><path d="M6 40c2-9 8-13 14-13s12 4 14 13z" fill="#f4f4f5"/></svg>',
  );

/** Components that show records. */
export function DataShowcases() {
  return (
    <>
      <Showcase
        id="card"
        title="Card"
        source="components/ui/card.tsx"
        description="Use a card to group the content and the actions of one thing."
      >
        <div className="grid w-full gap-4 sm:grid-cols-2">
          <Card>
            <CardHeader>
              <CardTitle>Team plan</CardTitle>
              <CardDescription>10 seats. Billed each month.</CardDescription>
              <CardAction>
                <Button variant="ghost" size="icon-sm" aria-label="Plan actions">
                  <MoreHorizontalIcon />
                </Button>
              </CardAction>
            </CardHeader>
            <CardContent className="text-sm">The plan renews on Jan 1, 2027.</CardContent>
            <CardFooter>
              <Button size="sm">Change the plan</Button>
            </CardFooter>
          </Card>
          <Card size="sm">
            <CardHeader>
              <CardTitle>Revenue this month</CardTitle>
              <CardDescription>Small card</CardDescription>
            </CardHeader>
            <CardContent>
              <span className="text-2xl font-semibold tabular-nums">$48,200</span>
            </CardContent>
          </Card>
        </div>
      </Showcase>

      <Showcase
        id="table"
        title="Table"
        source="components/ui/table.tsx"
        description="Use a table to show rows of records that have the same fields."
      >
        <Table>
          <TableCaption>Invoices sent in December.</TableCaption>
          <TableHeader>
            <TableRow>
              <TableHead>Invoice</TableHead>
              <TableHead>Customer</TableHead>
              <TableHead>Status</TableHead>
              <TableHead className="text-right">Amount</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {INVOICES.map((invoice) => (
              <TableRow key={invoice.id}>
                <TableCell className="font-medium">{invoice.id}</TableCell>
                <TableCell>{invoice.customer}</TableCell>
                <TableCell>
                  <Badge variant={invoice.status === "Paid" ? "secondary" : "outline"}>
                    {invoice.status}
                  </Badge>
                </TableCell>
                <TableCell className="text-right tabular-nums">{invoice.amount}</TableCell>
              </TableRow>
            ))}
          </TableBody>
          <TableFooter>
            <TableRow>
              <TableCell colSpan={3}>Total</TableCell>
              <TableCell className="text-right tabular-nums">$9,410.00</TableCell>
            </TableRow>
          </TableFooter>
        </Table>
      </Showcase>

      <Showcase
        id="item"
        title="Item"
        source="components/ui/item.tsx"
        description="Use an item for one row in a list of things, such as files or settings."
      >
        <Example label="Variants">
          <ItemGroup className="w-full max-w-md">
            <Item variant="outline">
              <ItemMedia variant="icon">
                <FileTextIcon />
              </ItemMedia>
              <ItemContent>
                <ItemTitle>Contract-Northwind-2027.pdf</ItemTitle>
                <ItemDescription>Signed by Priya Raman on Dec 10.</ItemDescription>
              </ItemContent>
              <ItemActions>
                <Button variant="outline" size="sm">
                  Open
                </Button>
              </ItemActions>
            </Item>
            <ItemSeparator />
            <Item variant="muted" size="sm" render={<a href="#item" />}>
              <ItemMedia variant="icon">
                <BadgeCheckIcon />
              </ItemMedia>
              <ItemContent>
                <ItemTitle>Your email address is verified.</ItemTitle>
              </ItemContent>
              <ItemActions>
                <ChevronRightIcon className="size-4" />
              </ItemActions>
            </Item>
          </ItemGroup>
        </Example>
      </Showcase>

      <Showcase
        id="avatar"
        title="Avatar"
        source="components/ui/avatar.tsx"
        description="Use an avatar to show a person. The fallback shows the initials when there is no image."
      >
        <Example label="Sizes">
          <Avatar size="sm">
            <AvatarFallback>MC</AvatarFallback>
          </Avatar>
          <Avatar>
            <AvatarFallback>PR</AvatarFallback>
          </Avatar>
          <Avatar size="lg">
            <AvatarFallback>DW</AvatarFallback>
          </Avatar>
        </Example>
        <Example label="With an image, and with a status badge">
          <Avatar>
            <AvatarImage src={AVATAR_IMAGE} alt="Priya Raman" />
            <AvatarFallback>PR</AvatarFallback>
          </Avatar>
          <Avatar>
            <AvatarFallback>MC</AvatarFallback>
            <AvatarBadge />
          </Avatar>
        </Example>
        <Example label="Group">
          <AvatarGroup>
            <Avatar>
              <AvatarFallback>PR</AvatarFallback>
            </Avatar>
            <Avatar>
              <AvatarFallback>MC</AvatarFallback>
            </Avatar>
            <Avatar>
              <AvatarFallback>DW</AvatarFallback>
            </Avatar>
            <AvatarGroupCount>+4</AvatarGroupCount>
          </AvatarGroup>
        </Example>
      </Showcase>

      <Showcase
        id="badge"
        title="Badge"
        source="components/ui/badge.tsx"
        description="Use a badge to show a short status or a count."
      >
        <Example label="Variants">
          <Badge>Default</Badge>
          <Badge variant="secondary">Paid</Badge>
          <Badge variant="outline">Draft</Badge>
          <Badge variant="ghost">Archived</Badge>
          <Badge variant="destructive">Overdue</Badge>
          <Badge variant="link" render={<a href="#badge" />}>
            Link
          </Badge>
        </Example>
        <Example label="With an icon">
          <Badge variant="secondary">
            <BadgeCheckIcon data-icon="inline-start" />
            Verified
          </Badge>
        </Example>
      </Showcase>

      <CarouselShowcase />
      <ChartShowcase />
    </>
  );
}
