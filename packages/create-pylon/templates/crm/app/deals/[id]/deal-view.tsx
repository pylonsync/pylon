"use client";

import { Link, callFn, useRouter } from "@pylonsync/react";
import { ChevronRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { reportFailure } from "@/lib/report-failure";
import { PageHeader } from "@/components/page-header";
import { EmptyState } from "@/components/empty-state";
import { ActivityTimeline } from "@/components/activity-timeline";
import { ConfirmDelete } from "@/components/confirm-delete";
import { DealDetails } from "@/components/deal-details";
import { StageBadge } from "@/components/stage-badge";
import { money } from "@/lib/pipeline";
import { RequireAuth } from "@/components/require-auth";
import { Workspace, type WorkspaceData } from "../../workspace";

export function DealView({ dealId }: { dealId: string }) {
  return (
    <RequireAuth>
      <Workspace pathname="/">{(data) => <Deal data={data} dealId={dealId} />}</Workspace>
    </RequireAuth>
  );
}

function Deal({ data, dealId }: { data: WorkspaceData; dealId: string }) {
  const router = useRouter();
  const deal = data.deals.find((d) => d.id === dealId);

  if (!deal) {
    return (
      <>
        <PageHeader title="Deal" />
        <EmptyState
          title={data.loading ? "Loading deal…" : "Deal not found"}
          description={data.loading ? undefined : "It may have been deleted, or the link is wrong."}
          action={
            data.loading ? undefined : (
              <Button size="sm" variant="secondary" render={<Link href="/" />}>
                Back to pipeline
              </Button>
            )
          }
        />
      </>
    );
  }

  const contact = data.contacts.find((c) => c.id === deal.contactId) ?? null;
  const activities = data.activities.filter((a) => a.dealId === deal.id);
  const company = data.companyName(deal.companyId);

  return (
    <>
      <PageHeader
        title={deal.title}
        leading={
          <Link
            href="/"
            className="hidden items-center gap-1 text-sm text-muted-foreground transition-colors hover:text-foreground md:inline-flex"
          >
            Pipeline
            <ChevronRight className="size-3.5" />
          </Link>
        }
      >
        <ConfirmDelete
          title="Delete this deal?"
          description={`"${deal.title}" and its activity are deleted for everyone.`}
          onDelete={() =>
            reportFailure("The deal was not deleted", async () => {
              await callFn("deleteDeal", { dealId: deal.id });
              toast("Deal deleted", { description: deal.title });
              router.push("/");
            })
          }
        />
      </PageHeader>

      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto grid max-w-5xl gap-6 px-4 py-5 md:px-8 md:py-8 lg:grid-cols-[minmax(0,1fr)_280px] lg:gap-10">
          <div className="min-w-0 space-y-6">
            <div>
              <div className="mb-2 flex items-center gap-2 text-sm">
                <StageBadge stage={deal.stage} />
                {company ? (
                  <>
                    <span aria-hidden="true" className="text-muted-foreground/60">·</span>
                    <span className="truncate text-muted-foreground">{company}</span>
                  </>
                ) : null}
              </div>
              <h2 className="text-2xl font-semibold leading-tight tracking-tight md:text-3xl">
                {deal.title}
              </h2>
              <p className="tabular mt-1.5 text-xl font-medium text-muted-foreground">
                {money(deal.value)}
              </p>
            </div>

            <section aria-labelledby="activity-heading">
              <h3 id="activity-heading" className="mb-3 text-sm font-semibold">
                Activity
                <span className="tabular ml-1.5 font-normal text-muted-foreground">
                  {activities.length}
                </span>
              </h3>
              <ActivityTimeline
                activities={activities}
                ownerName={data.ownerName}
                onLog={(kind, body) =>
                  reportFailure("The activity was not logged", () =>
                    callFn("logActivity", {
                      kind,
                      body,
                      dealId: deal.id,
                      ...(deal.companyId ? { companyId: deal.companyId } : {}),
                    }),
                  )
                }
              />
            </section>
          </div>

          <aside className="order-first lg:order-none">
            {/* The same mutation the board uses, so the change is logged. */}
            <DealDetails
              deal={deal}
              owner={data.ownerName(deal.ownerId)}
              company={company}
              contact={contact}
              onStageChange={(stage) =>
                void reportFailure("The stage did not change", () =>
                  callFn("moveDeal", { dealId: deal.id, stage }),
                ).catch(() => {})
              }
            />
          </aside>
        </div>
      </div>
    </>
  );
}
