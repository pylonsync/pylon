import { afterEach, expect, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { DataTable } from "../components/data-table";
import { Button } from "../components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "../components/ui/dropdown-menu";

afterEach(cleanup);

const rows = [{ id: "1", name: "Acme" }];

test("a row menu runs its item without opening the row", async () => {
  const opened: string[] = [];
  const chosen: string[] = [];
  render(
    <DataTable
      rows={rows}
      onRowClick={(row) => opened.push(row.id)}
      columns={[
        { key: "name", header: "Name", cell: (row) => row.name },
        {
          key: "actions",
          header: "",
          cell: (row) => (
            <DropdownMenu>
              <DropdownMenuTrigger render={<Button aria-label={`Actions for ${row.name}`} />} />
              <DropdownMenuContent>
                <DropdownMenuItem onSelect={() => chosen.push(row.id)}>Archive</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          ),
        },
      ]}
    />,
  );
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name: "Actions for Acme" }));
  });
  await act(async () => {
    fireEvent.click(screen.getByRole("menuitem", { name: "Archive" }));
  });
  expect(chosen).toEqual(["1"]);
  expect(opened).toEqual([]);

  fireEvent.click(screen.getByText("Acme"));
  expect(opened).toEqual(["1"]);
});
