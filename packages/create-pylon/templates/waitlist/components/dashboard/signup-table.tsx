"use client";

import { useMemo, useState } from "react";
import { Download, Search, SearchX, UsersRound } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardHeader, CardTitle } from "@/components/ui/card";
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
import type { SignupRow } from "@/lib/stats";

const PAGE = 50;

/**
 * Every signup, newest first, with a search box and a CSV export. The number
 * is the join order: the first signup is No. 1.
 */
export function SignupTable({
  signups,
  onExport,
}: {
  signups: SignupRow[];
  onExport: () => void;
}) {
  const [query, setQuery] = useState("");
  const [shown, setShown] = useState(PAGE);

  const filtered = useMemo(() => {
    const needle = query.trim().toLowerCase();
    if (!needle) return signups;
    return signups.filter((signup) => signup.email.toLowerCase().includes(needle));
  }, [query, signups]);

  const position = useMemo(() => {
    const byId = new Map<string, number>();
    signups.forEach((signup, i) => byId.set(signup.id, signups.length - i));
    return byId;
  }, [signups]);

  return (
    <Card className="gap-0 pb-0">
      <CardHeader className="flex flex-col gap-3 border-b pb-4 sm:flex-row sm:items-center sm:justify-between">
        <CardTitle className="font-display text-[17px]">
          Signups{" "}
          <span className="font-mono-ui text-[13px] font-normal text-muted-foreground">
            {filtered.length.toLocaleString("en-US")}
          </span>
        </CardTitle>
        <CardAction className="col-start-1 row-start-auto flex w-full items-center gap-2 justify-self-stretch sm:w-auto">
          <InputGroup className="flex-1 sm:w-56 sm:flex-none">
            <InputGroupAddon>
              <Search />
            </InputGroupAddon>
            <InputGroupInput
              value={query}
              onChange={(event) => {
                setQuery(event.target.value);
                setShown(PAGE);
              }}
              placeholder="Search email"
              aria-label="Search signups"
            />
          </InputGroup>
          <Button variant="outline" onClick={onExport} disabled={signups.length === 0}>
            <Download />
            Export CSV
          </Button>
        </CardAction>
      </CardHeader>

      {filtered.length === 0 ? (
        signups.length === 0 ? (
          <EmptyState
            icon={<UsersRound />}
            title="No signups"
            description="A signup shows here when someone joins on the landing page."
          />
        ) : (
          <EmptyState
            icon={<SearchX />}
            title="No match"
            description="No email contains this text."
            action={
              <Button variant="outline" size="sm" onClick={() => setQuery("")}>
                Clear search
              </Button>
            }
          />
        )
      ) : (
        <>
          <Table aria-label="Signups">
            <TableHeader>
              <TableRow className="hover:bg-transparent">
                <TableHead className="hidden w-16 pl-5 sm:table-cell">No.</TableHead>
                <TableHead className="pl-4 sm:pl-2">Email</TableHead>
                <TableHead className="pr-4 text-right sm:pr-5">Joined</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {filtered.slice(0, shown).map((signup) => (
                <TableRow key={signup.id}>
                  <TableCell className="hidden pl-5 font-mono-ui text-xs tabular-nums text-muted-foreground sm:table-cell">
                    {position.get(signup.id)}
                  </TableCell>
                  <TableCell className="max-w-0 truncate pl-4 sm:pl-2">{signup.email}</TableCell>
                  <TableCell className="w-36 pr-4 text-right font-mono-ui text-xs text-muted-foreground sm:pr-5">
                    {formatDateTime(signup.createdAt)}
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
          {filtered.length > shown ? (
            <div className="border-t p-2">
              <Button
                variant="ghost"
                className="w-full text-muted-foreground"
                onClick={() => setShown((n) => n + PAGE)}
              >
                Show {Math.min(PAGE, filtered.length - shown)} more
              </Button>
            </div>
          ) : null}
        </>
      )}
    </Card>
  );
}
