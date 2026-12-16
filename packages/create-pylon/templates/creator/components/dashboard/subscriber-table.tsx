"use client";

import { useMemo, useState } from "react";
import { Download, Search, Users } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { InputGroup, InputGroupAddon, InputGroupInput } from "@/components/ui/input-group";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { EmptyState } from "@/components/empty-state";
import { formatDateTime } from "@/lib/format";
import type { SubscriberRow } from "@/lib/stats";

const PAGE = 50;

/**
 * Every subscriber, newest first, with a search box, a CSV export and 50 rows
 * at a time. The number is the join order: the first subscriber is No. 1.
 */
export function SubscriberTable({
  subscribers,
  onExport,
}: {
  subscribers: SubscriberRow[];
  onExport: () => void;
}) {
  const [query, setQuery] = useState("");
  const [shown, setShown] = useState(PAGE);
  const filtered = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return subscribers;
    return subscribers.filter((s) => s.email.toLowerCase().includes(needle));
  }, [query, subscribers]);
  const position = useMemo(() => {
    const byId = new Map<string, number>();
    subscribers.forEach((s, index) => byId.set(s.id, subscribers.length - index));
    return byId;
  }, [subscribers]);

  return (
    <Card className="gap-0 pb-0">
      <CardHeader className="border-b pb-4">
        <CardTitle>
          <h2>
            All subscribers{" "}
            <span className="text-sm font-normal text-muted-foreground tabular-nums">
              {filtered.length.toLocaleString("en-US")}
            </span>
          </h2>
        </CardTitle>
        <CardAction>
          <Button variant="outline" size="sm" disabled={subscribers.length === 0} onClick={onExport}>
            <Download data-icon="inline-start" />
            Export CSV
          </Button>
        </CardAction>
        <InputGroup className="col-span-full mt-2 sm:max-w-64">
          <InputGroupAddon>
            <Search />
          </InputGroupAddon>
          <InputGroupInput
            type="search"
            value={query}
            placeholder="Search email"
            aria-label="Search subscribers"
            onChange={(event) => {
              setQuery(event.target.value);
              setShown(PAGE);
            }}
          />
        </InputGroup>
      </CardHeader>
      <CardContent className="px-0">
        {filtered.length === 0 ? (
          <EmptyState
            icon={<Users />}
            title={subscribers.length === 0 ? "No subscribers yet" : "No emails match"}
            description={
              subscribers.length === 0
                ? "Subscribers show here when they sign up."
                : "Change the search to see more subscribers."
            }
          />
        ) : (
          <>
            <Table aria-label="Subscribers" className="table-fixed">
              <TableHeader>
                <TableRow className="hover:bg-transparent">
                  <TableHead className="hidden w-16 pl-4 sm:table-cell">No.</TableHead>
                  <TableHead className="pl-4 sm:pl-2">Email</TableHead>
                  <TableHead className="w-36 pr-4 text-right">Joined</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {filtered.slice(0, shown).map((subscriber) => (
                  <TableRow key={subscriber.id}>
                    <TableCell className="hidden pl-4 text-muted-foreground tabular-nums sm:table-cell">
                      {position.get(subscriber.id)}
                    </TableCell>
                    <TableCell className="truncate pl-4 sm:pl-2">{subscriber.email}</TableCell>
                    <TableCell className="pr-4 text-right text-muted-foreground tabular-nums">
                      {formatDateTime(subscriber.createdAt)}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
            {filtered.length > shown ? (
              <div className="border-t p-2">
                <Button variant="ghost" className="w-full" onClick={() => setShown((n) => n + PAGE)}>
                  Show {Math.min(PAGE, filtered.length - shown)} more
                </Button>
              </div>
            ) : null}
          </>
        )}
      </CardContent>
    </Card>
  );
}
