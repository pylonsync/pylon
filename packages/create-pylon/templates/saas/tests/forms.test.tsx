import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { PlanCard } from "../components/billing/plan-card";
import { BillingView } from "../app/dashboard/billing-view";
import { ConfirmDialog } from "../components/confirm-dialog";
import { MembersPage } from "../components/members/members-page";
import { MEMBER_SKELETON_ROWS } from "../lib/workspace";
import { InviteDialog } from "../components/members/invite-dialog";
import { InviteTable } from "../components/members/invite-table";
import { SetupChecklist } from "../components/overview/setup-checklist";
import { ProjectDialog } from "../components/projects/project-dialog";
import { TaskDialog } from "../components/board/task-dialog";

afterEach(cleanup);

// These components take data and callbacks as props, so the tests need no
// Pylon mocks. The app/dashboard/*-view.tsx containers own the server calls.

test("the project dialog sends the trimmed name and description", async () => {
  const onSave = mock(async () => {});
  const onOpenChange = mock(() => {});
  render(<ProjectDialog open onOpenChange={onOpenChange} onSave={onSave} />);
  fireEvent.change(screen.getByLabelText("Name"), { target: { value: "  Launch  " } });
  fireEvent.change(screen.getByLabelText("Description"), { target: { value: " Ship it " } });
  fireEvent.click(screen.getByRole("button", { name: "Create project" }));
  await waitFor(() =>
    expect(onSave).toHaveBeenCalledWith(
      { name: "Launch", description: "Ship it" },
      { name: "Launch", description: "Ship it" },
    ),
  );
  await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
});

test("the project dialog stays open and shows the error when the save fails", async () => {
  const onOpenChange = mock(() => {});
  render(
    <ProjectDialog
      open
      project={{ id: "p", orgId: "o", name: "Docs", createdAt: "2026-01-01T00:00:00Z" }}
      onOpenChange={onOpenChange}
      onSave={async () => {
        throw new Error("The name is in use.");
      }}
    />,
  );
  expect(screen.getByRole("heading", { name: "Edit project" })).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: "Save changes" }));
  expect(await screen.findByText("The name is in use.")).toBeDefined();
  expect(onOpenChange).not.toHaveBeenCalled();
});

test("the task dialog saves the fields of a new task", async () => {
  const onSave = mock(async () => {});
  render(
    <TaskDialog
      open
      initialStatus="in_progress"
      members={[{ userId: "u1", name: "Dana" }]}
      today="2026-03-10"
      onOpenChange={() => {}}
      onSave={onSave}
    />,
  );
  fireEvent.change(screen.getByLabelText("Title"), { target: { value: "Write the brief" } });
  fireEvent.click(screen.getByRole("button", { name: "Create task" }));
  await waitFor(() =>
    expect(onSave).toHaveBeenCalledWith(
      {
        title: "Write the brief",
        status: "in_progress",
        priority: "none",
        assigneeId: "",
        dueDate: "",
      },
      { title: "Write the brief" },
    ),
  );
});

test("an edit sends only the fields that changed from the values the form opened with", async () => {
  const onSave = mock(async () => {});
  const task = {
    id: "t1",
    orgId: "o",
    projectId: "p",
    title: "Brief",
    status: "todo",
    priority: "high",
    assigneeId: "u1",
    assigneeName: "Dana",
    dueDate: "2026-03-12",
    createdAt: "2026-03-01T00:00:00Z",
  };
  const { rerender } = render(
    <TaskDialog
      open
      task={task}
      initialStatus="todo"
      members={[{ userId: "u1", name: "Dana" }]}
      today="2026-03-10"
      onOpenChange={() => {}}
      onSave={onSave}
      onDelete={() => {}}
    />,
  );
  // Another tab moves the task while the dialog is open.
  rerender(
    <TaskDialog
      open
      task={{ ...task, status: "done", priority: "low" }}
      initialStatus="todo"
      members={[{ userId: "u1", name: "Dana" }]}
      today="2026-03-10"
      onOpenChange={() => {}}
      onSave={onSave}
      onDelete={() => {}}
    />,
  );
  fireEvent.change(screen.getByLabelText("Title"), { target: { value: "Brief v2" } });
  fireEvent.click(screen.getByRole("button", { name: "Save changes" }));
  await waitFor(() => expect(onSave).toHaveBeenCalled());
  expect((onSave.mock.calls[0] as unknown[])[1]).toEqual({ title: "Brief v2" });
});

test("a project edit that clears the description sends an empty description and no name", async () => {
  const onSave = mock(async () => {});
  render(
    <ProjectDialog
      open
      project={{ id: "p1", orgId: "o", name: "Launch", description: "Ship it", createdAt: "2026-03-01T00:00:00Z" }}
      onOpenChange={() => {}}
      onSave={onSave}
    />,
  );
  fireEvent.change(screen.getByLabelText(/Description/), { target: { value: "" } });
  fireEvent.click(screen.getByRole("button", { name: /Save/ }));
  await waitFor(() => expect(onSave).toHaveBeenCalled());
  expect((onSave.mock.calls[0] as unknown[])[1]).toEqual({ description: "" });
});

test("the invite dialog opens from its button and sends the email", async () => {
  const onInvite = mock(async () => {});
  render(<InviteDialog onInvite={onInvite} />);
  fireEvent.click(screen.getByRole("button", { name: "Invite" }));
  fireEvent.change(await screen.findByLabelText("Email"), { target: { value: "sam@example.com" } });
  fireEvent.click(screen.getByRole("button", { name: "Send invite" }));
  await waitFor(() => expect(onInvite).toHaveBeenCalledWith("sam@example.com"));
});

test("the setup checklist marks done steps and hides the dismiss button from members", () => {
  const state = { orgId: "o", hasProject: true, hasTeammate: false, hasBilling: false, canDismiss: false };
  render(<SetupChecklist state={state} onDismiss={() => {}} />);
  expect(screen.getByText("1/3")).toBeDefined();
  expect(screen.getByText("(done)")).toBeDefined();
  expect(screen.getByRole("link", { name: /Invite a teammate/ }).getAttribute("href")).toBe("/dashboard/members");
  expect(screen.queryByRole("button", { name: "Hide the setup steps" })).toBeNull();
});

test("a failed revoke keeps the invite row and its button", async () => {
  const onRevoke = mock(async () => {
    throw new Error("Not allowed.");
  });
  render(
    <InviteTable
      invites={[{ id: "i1", email: "sam@example.com", role: "member", expiresAt: "2026-03-20T00:00:00Z" }]}
      onRevoke={onRevoke}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Revoke" }));
  await waitFor(() => expect(onRevoke).toHaveBeenCalled());
  expect(await screen.findByRole("button", { name: "Revoke" })).toBeDefined();
  expect(screen.getByText("sam@example.com")).toBeDefined();
});

test("the confirm dialog stays open when the action fails, and closes when it works", async () => {
  const onOpenChange = mock(() => {});
  const { rerender } = render(
    <ConfirmDialog
      open
      onOpenChange={onOpenChange}
      title="Delete this task?"
      description="This cannot be undone."
      confirmLabel="Delete task"
      pendingLabel="Deleting…"
      onConfirm={async () => {
        throw new Error("Refused.");
      }}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Delete task" }));
  await waitFor(() => expect(screen.getByRole("button", { name: "Delete task" })).toBeDefined());
  expect(onOpenChange).not.toHaveBeenCalled();
  rerender(
    <ConfirmDialog
      open
      onOpenChange={onOpenChange}
      title="Delete this task?"
      description="This cannot be undone."
      confirmLabel="Delete task"
      pendingLabel="Deleting…"
      onConfirm={async () => {}}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Delete task" }));
  await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
});

test("the assignee select has a clear button once someone is chosen", () => {
  render(
    <TaskDialog
      open
      task={{
        id: "t1",
        orgId: "o",
        projectId: "p",
        title: "Brief",
        status: "todo",
        assigneeId: "u1",
        assigneeName: "Dana",
        createdAt: "2026-03-01T00:00:00Z",
      }}
      members={[{ userId: "u1", name: "Dana" }]}
      today="2026-03-10"
      onOpenChange={() => {}}
      onSave={async () => {}}
      onDelete={() => {}}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Clear the assignee" }));
  expect(screen.queryByRole("button", { name: "Clear the assignee" })).toBeNull();
});

test("the cancel dialog stays open and shows the error when Stripe refuses the cancel", async () => {
  const onCancel = mock(async () => {
    throw new Error("Stripe is not available.");
  });
  render(
    <PlanCard
      subscription={{ id: "s1", referenceId: "o", plan: "pro", status: "active", currentPeriodEnd: "2026-04-01T00:00:00Z" }}
      canManage
      interval="annual"
      busy={null}
      error={null}
      onIntervalChange={() => {}}
      onUpgrade={() => {}}
      onManage={() => {}}
      onCancel={onCancel}
      onRestore={() => {}}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Cancel subscription" }));
  const dialog = await screen.findByRole("alertdialog");
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel subscription" }));
  await waitFor(() => expect(onCancel).toHaveBeenCalled());
  expect(await within(dialog).findByText("The subscription was not canceled")).toBeDefined();
  expect(screen.getByRole("alertdialog")).toBeDefined();
});

test("two subscriptions with the same plan and renewal date show their interval and id", async () => {
  const renews = "2026-04-01T00:00:00Z";
  render(
    <BillingView
      tenantId="o"
      role="owner"
      subscriptions={[
        { id: "s1", referenceId: "o", plan: "pro", status: "trialing", currentPeriodEnd: renews, stripeSubscriptionId: "sub_month", annual: false },
        { id: "s2", referenceId: "o", plan: "pro", status: "trialing", currentPeriodEnd: renews, stripeSubscriptionId: "sub_year", annual: true },
      ]}
    />,
  );
  expect(screen.getByText("Billed monthly.")).toBeDefined();
  expect(screen.getByText("Billed yearly.")).toBeDefined();
  expect(screen.getByText("sub_month")).toBeDefined();
  expect(screen.getByText("sub_year")).toBeDefined();

  // Another subscription renews, so the cancel does not move the workspace to the free plan.
  fireEvent.click(screen.getAllByRole("button", { name: "Cancel subscription" })[0]!);
  const dialog = await screen.findByRole("alertdialog");
  expect(within(dialog).getByText(/The workspace stays on Pro because another subscription renews/)).toBeDefined();
  expect(within(dialog).queryByText(/free plan/)).toBeNull();
});

test("a renewing subscription with no resolved plan does not keep the workspace on Pro", async () => {
  // The webhook stores plan "pending" when it cannot resolve the price; the
  // server grants Pro only for plan "pro".
  render(
    <BillingView
      tenantId="o"
      role="owner"
      subscriptions={[
        { id: "s1", referenceId: "o", plan: "pro", status: "active", currentPeriodEnd: "2026-04-01T00:00:00Z", stripeSubscriptionId: "sub_pro" },
        { id: "s2", referenceId: "o", plan: "pending", status: "active", currentPeriodEnd: "2026-04-01T00:00:00Z", stripeSubscriptionId: "sub_pending" },
      ]}
    />,
  );
  fireEvent.click(screen.getAllByRole("button", { name: "Cancel subscription" })[0]!);
  const dialog = await screen.findByRole("alertdialog");
  expect(within(dialog).getByText(/Then the workspace moves to the free plan/)).toBeDefined();
  expect(within(dialog).queryByText(/stays on Pro/)).toBeNull();
});

test("one subscription shows no id, and its cancel moves the workspace to the free plan", async () => {
  render(
    <BillingView
      tenantId="o"
      role="owner"
      subscriptions={[
        { id: "s1", referenceId: "o", plan: "pro", status: "active", currentPeriodEnd: "2026-04-01T00:00:00Z", stripeSubscriptionId: "sub_1" },
      ]}
    />,
  );
  expect(screen.queryByText("sub_1")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Cancel subscription" }));
  const dialog = await screen.findByRole("alertdialog");
  expect(within(dialog).getByText(/Then the workspace moves to the free plan/)).toBeDefined();
});

test("the members tab shows no count while the roster loads past the server's cap", () => {
  const props = {
    members: null,
    invites: null,
    canManage: false,
    onInvite: async () => {},
    onRoleChange: () => {},
    onRemove: async () => {},
    onRevoke: async () => {},
  };
  const { rerender } = render(<MembersPage {...props} memberCount={MEMBER_SKELETON_ROWS + 1} />);
  expect(screen.getByRole("tab", { name: "Members" }).textContent).toBe("Members");
  rerender(<MembersPage {...props} memberCount={3} />);
  expect(screen.getByRole("tab", { name: /Members/ }).textContent).toBe("Members3");
});
