"use client";

import {
  Breadcrumb,
  BreadcrumbEllipsis,
  BreadcrumbItem,
  BreadcrumbLink,
  BreadcrumbList,
  BreadcrumbPage,
  BreadcrumbSeparator,
} from "@/components/ui/breadcrumb";
import { Badge } from "@/components/ui/badge";
import {
  Pagination,
  PaginationContent,
  PaginationEllipsis,
  PaginationItem,
  PaginationLink,
  PaginationNext,
  PaginationPrevious,
} from "@/components/ui/pagination";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { Example, Showcase } from "../showcase";
import { SidebarShowcase } from "./sidebar-showcase";

/** Ways to move between pages and panels. */
export function NavigationShowcases() {
  return (
    <>
      <Showcase
        id="breadcrumb"
        title="Breadcrumb"
        source="components/ui/breadcrumb.tsx"
        description="Use a breadcrumb to show where a page is in a hierarchy of records."
      >
        <Example label="Default">
          <Breadcrumb>
            <BreadcrumbList>
              <BreadcrumbItem>
                <BreadcrumbLink href="#breadcrumb">Customers</BreadcrumbLink>
              </BreadcrumbItem>
              <BreadcrumbSeparator />
              <BreadcrumbItem>
                <BreadcrumbLink href="#breadcrumb">Northwind Traders</BreadcrumbLink>
              </BreadcrumbItem>
              <BreadcrumbSeparator />
              <BreadcrumbItem>
                <BreadcrumbPage>Invoice INV-1042</BreadcrumbPage>
              </BreadcrumbItem>
            </BreadcrumbList>
          </Breadcrumb>
        </Example>
        <Example label="With a collapsed level">
          <Breadcrumb>
            <BreadcrumbList>
              <BreadcrumbItem>
                <BreadcrumbLink href="#breadcrumb">Home</BreadcrumbLink>
              </BreadcrumbItem>
              <BreadcrumbSeparator />
              <BreadcrumbItem>
                <BreadcrumbEllipsis />
              </BreadcrumbItem>
              <BreadcrumbSeparator />
              <BreadcrumbItem>
                <BreadcrumbPage>Settings</BreadcrumbPage>
              </BreadcrumbItem>
            </BreadcrumbList>
          </Breadcrumb>
        </Example>
      </Showcase>

      <Showcase
        id="pagination"
        title="Pagination"
        source="components/ui/pagination.tsx"
        description="Use pagination to move between pages of a long list."
      >
        <Pagination>
          <PaginationContent>
            <PaginationItem>
              <PaginationPrevious href="#pagination" />
            </PaginationItem>
            <PaginationItem>
              <PaginationLink href="#pagination">1</PaginationLink>
            </PaginationItem>
            <PaginationItem>
              <PaginationLink href="#pagination" isActive>
                2
              </PaginationLink>
            </PaginationItem>
            <PaginationItem>
              <PaginationLink href="#pagination">3</PaginationLink>
            </PaginationItem>
            <PaginationItem>
              <PaginationEllipsis />
            </PaginationItem>
            <PaginationItem>
              <PaginationNext href="#pagination" />
            </PaginationItem>
          </PaginationContent>
        </Pagination>
      </Showcase>

      <Showcase
        id="tabs"
        title="Tabs"
        source="components/ui/tabs.tsx"
        description="Use tabs to switch between panels of one page, or to filter a list with counts."
      >
        <Example label="Default">
          <Tabs defaultValue="overview" className="w-full max-w-md">
            <TabsList>
              <TabsTrigger value="overview">Overview</TabsTrigger>
              <TabsTrigger value="invoices">Invoices</TabsTrigger>
              <TabsTrigger value="notes">Notes</TabsTrigger>
              <TabsTrigger value="files" disabled>
                Files
              </TabsTrigger>
            </TabsList>
            <TabsContent value="overview" className="pt-3 text-muted-foreground">
              Northwind Traders has 3 open deals worth $48,200.
            </TabsContent>
            <TabsContent value="invoices" className="pt-3 text-muted-foreground">
              2 invoices are due this month.
            </TabsContent>
            <TabsContent value="notes" className="pt-3 text-muted-foreground">
              The last note is from Dec 12.
            </TabsContent>
          </Tabs>
        </Example>
        <Example label="Line, with counts">
          <Tabs defaultValue="open">
            <TabsList variant="line">
              <TabsTrigger value="open">
                Open
                <Badge variant="secondary">12</Badge>
              </TabsTrigger>
              <TabsTrigger value="won">
                Won
                <Badge variant="secondary">4</Badge>
              </TabsTrigger>
              <TabsTrigger value="lost">
                Lost
                <Badge variant="secondary">2</Badge>
              </TabsTrigger>
            </TabsList>
          </Tabs>
        </Example>
      </Showcase>

      <SidebarShowcase />
    </>
  );
}
