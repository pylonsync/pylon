"use client";

import { useState } from "react";
import { useRouter } from "@pylonsync/react";
import { ArrowLeftRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { FilterTabs } from "@/components/filter-tabs";
import { MovementsTable } from "@/components/movements-table";
import { RequireAuth } from "@/components/require-auth";
import { REASONS } from "@/lib/stock";
import { Workspace, type WorkspaceData } from "../workspace";

/**
 * The ledger, newest first. Nobody can edit or delete a movement (the policy
 * refuses it), because that would change a past valuation and make the level
 * now impossible to explain. A correction is a new movement.
 */
export function MovementsView() {
  return (
    <RequireAuth>
      <Workspace pathname="/movements">{(data) => <Movements data={data} />}</Workspace>
    </RequireAuth>
  );
}

function Movements({ data }: { data: WorkspaceData }) {
  const router = useRouter();
  const [tab, setTab] = useState("all");

  const tabs = [
    { id: "all", label: "All", count: data.movements.length },
    ...REASONS.map((reason) => ({
      id: reason.id,
      label: reason.label,
      count: data.movements.filter((movement) => movement.reason === reason.id).length,
    })),
  ];
  const rows = data.movements
    .filter((movement) => tab === "all" || movement.reason === tab)
    .sort((a, b) => (b.createdAt ?? "").localeCompare(a.createdAt ?? ""));

  return (
    <>
      <PageHeader title="Movements" count={data.navCounts["/movements"]}>
        <Button size="sm" onClick={() => data.recordMovement()}>
          <ArrowLeftRight />
          <span className="max-sm:sr-only">Record movement</span>
        </Button>
      </PageHeader>

      <FilterTabs label="Reason" value={tab} onChange={setTab} tabs={tabs} />

      <MovementsTable
        movements={rows}
        loading={data.loading}
        productName={data.productName}
        actorName={data.actorName}
        onOpen={(movement) => router.push(`/products/${movement.productId}`)}
        empty={
          <EmptyState
            icon={<ArrowLeftRight />}
            title={tab === "all" ? "No movements" : "No movements for this reason"}
            description="Each change to stock is recorded here. On hand is the sum of these rows."
            action={
              <Button size="sm" onClick={() => data.recordMovement()}>
                <ArrowLeftRight />
                Record movement
              </Button>
            }
          />
        }
      />
    </>
  );
}
