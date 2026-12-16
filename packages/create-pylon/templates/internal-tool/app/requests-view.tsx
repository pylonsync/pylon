"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import { callFn, useRouter, useSearchParams } from "@pylonsync/react";
import { Plus } from "lucide-react";
import { Button } from "@/components/ui/button";
import { toast } from "@/components/ui/toast";
import { FilterTabs } from "@/components/filter-tabs";
import { PageHeader } from "@/components/page-header";
import { RequireAuth } from "@/components/require-auth";
import { RejectDialog } from "@/components/requests/reject-dialog";
import { RequestDialog } from "@/components/requests/request-dialog";
import { RequestPager } from "@/components/requests/request-pager";
import { RequestSheet } from "@/components/requests/request-sheet";
import { RequestToolbar } from "@/components/requests/request-toolbar";
import { RequestsTable } from "@/components/requests/requests-table";
import { reportFailure } from "@/lib/report-failure";
import {
  TABS,
  changedFields,
  draftOf,
  filterRequests,
  openRequest,
  paginate,
  sortRequests,
  tabCounts,
  withRequestParam,
  type RequestDraft,
  type SortId,
} from "@/lib/requests";
import { Workspace, type WorkspaceData } from "./workspace";

const PAGE_SIZE = 15;

export function RequestsView() {
  return (
    <RequireAuth>
      <Workspace pathname="/">{(data) => <Requests data={data} />}</Workspace>
    </RequireAuth>
  );
}

function Requests({ data }: { data: WorkspaceData }) {
  const router = useRouter();
  const params = useSearchParams();
  const [tab, setTab] = useState("pending");
  const [query, setQuery] = useState("");
  const [category, setCategory] = useState("");
  const [sort, setSort] = useState<SortId>("newest");
  const [page, setPage] = useState(1);
  const [creating, setCreating] = useState(false);
  // The ids of the request in the edit and reject dialogs. They stay set
  // while the list re-renders, so a sync does not close a dialog.
  const [editingId, setEditingId] = useState<string | null>(null);
  const [rejectingId, setRejectingId] = useState<string | null>(null);
  // True when this page added `?request=` to the history, so closing the
  // sheet goes back one entry and Back does not open it again.
  const pushedSheet = useRef(false);

  // The ⌘K "New request" action navigates here with ?new=request.
  useEffect(() => {
    if (params.get("new") !== "request") return;
    setCreating(true);
    const rest = new URLSearchParams(params);
    rest.delete("new");
    const search = rest.toString();
    router.replace(search ? `/?${search}` : "/");
  }, [params, router]);

  const open = openRequest(data.requests, params.get("request"));

  function openSheet(id: string) {
    pushedSheet.current = true;
    router.push(withRequestParam(window.location.pathname, window.location.search, id));
  }
  function closeSheet() {
    if (pushedSheet.current) {
      pushedSheet.current = false;
      router.back();
    } else {
      router.replace(withRequestParam(window.location.pathname, window.location.search, null));
    }
  }

  const filter = { query, category };
  const counts = useMemo(() => tabCounts(data.requests, filter), [data.requests, query, category]);
  const shown = useMemo(
    () => sortRequests(filterRequests(data.requests, { tab, query, category }), sort),
    [data.requests, tab, query, category, sort],
  );
  const current = paginate(shown, page, PAGE_SIZE);

  // A changed filter starts again at the first page.
  const resetPage = <T,>(set: (value: T) => void) => (value: T) => {
    set(value);
    setPage(1);
  };

  const activities = useMemo(
    () =>
      open
        ? data.activities
            .filter((a) => a.requestId === open.id)
            .sort((a, b) => (a.createdAt ?? "").localeCompare(b.createdAt ?? ""))
        : [],
    [data.activities, open],
  );

  const editing = data.requests.find((r) => r.id === editingId) ?? null;
  const rejecting = data.requests.find((r) => r.id === rejectingId) ?? null;
  // The edit and reject dialogs close when the request leaves the state
  // they need: an admin decided it, or the caller lost the right.
  const canEdit = (r: typeof open) => !!r && r.status === "pending" && r.requesterId === data.me.userId;
  const canDecide = (r: typeof open) => !!r && r.status === "pending" && data.isAdmin;

  async function create(draft: RequestDraft) {
    const { id } = await callFn<{ id: string }>("createRequest", { ...draft });
    setCreating(false);
    setTab("pending");
    toast("Request filed", { description: draft.title });
    openSheet(id);
  }

  async function saveEdit(draft: RequestDraft) {
    if (!editing) return;
    const changes = changedFields(draftOf(editing), draft);
    if (Object.keys(changes).length > 0) {
      await callFn("editRequest", { requestId: editing.id, ...changes });
      toast("Request saved", { description: draft.title });
    }
    setEditingId((id) => (id === editing.id ? null : id));
  }

  async function approve(id: string, title: string) {
    await reportFailure("The request was not approved", () =>
      callFn("decideRequest", { requestId: id, decision: "approved" }),
    );
    toast("Request approved", { description: title });
  }

  async function reject(note: string) {
    if (!rejecting) return;
    const { id, title } = rejecting;
    await callFn("decideRequest", { requestId: id, decision: "rejected", note });
    toast("Request rejected", { description: title });
    setRejectingId((current) => (current === id ? null : current));
  }

  const newButton = (
    <Button size="sm" onClick={() => setCreating(true)}>
      <Plus />
      New request
    </Button>
  );

  const searching = query.trim() !== "" || category !== "";

  return (
    <>
      <PageHeader title="Requests">{newButton}</PageHeader>
      <FilterTabs
        label="Status"
        value={tab}
        onChange={resetPage(setTab)}
        tabs={TABS.map((t) => ({ ...t, count: counts[t.id] }))}
      />
      <RequestToolbar
        query={query}
        category={category}
        sort={sort}
        onQueryChange={resetPage(setQuery)}
        onCategoryChange={resetPage(setCategory)}
        onSortChange={resetPage(setSort)}
      />
      <RequestsTable
        rows={current.rows}
        loading={data.loading}
        emptyTitle={searching ? "No requests match" : "No requests here"}
        emptyDescription={
          searching
            ? "Change the search or the category."
            : "A request asks an admin to approve a purchase, a trip or access."
        }
        emptyAction={searching ? undefined : newButton}
        onOpen={(row) => openSheet(row.id)}
      />
      <RequestPager page={current} onPageChange={setPage} />

      <RequestSheet
        request={open}
        activities={activities}
        canDecide={canDecide(open)}
        canEdit={canEdit(open)}
        onOpenChange={(next) => {
          if (!next) closeSheet();
        }}
        onApprove={() => (open ? approve(open.id, open.title) : Promise.resolve())}
        onReject={() => open && setRejectingId(open.id)}
        onEdit={() => open && setEditingId(open.id)}
        onComment={async (text) => {
          if (open) await callFn("addComment", { requestId: open.id, text });
        }}
      />

      <RequestDialog mode="new" open={creating} onOpenChange={setCreating} onSubmit={create} />
      <RequestDialog
        mode="edit"
        open={canEdit(editing)}
        initial={editing ? draftOf(editing) : undefined}
        onOpenChange={(next) => {
          if (!next) setEditingId(null);
        }}
        onSubmit={saveEdit}
      />
      <RejectDialog
        title={canDecide(rejecting) && rejecting ? rejecting.title : null}
        onOpenChange={(next) => {
          if (!next) setRejectingId(null);
        }}
        onReject={reject}
      />
    </>
  );
}
