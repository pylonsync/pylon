import { afterEach, expect, mock, test } from "bun:test";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ConfirmDialog } from "../components/confirm-dialog";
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
  await waitFor(() => expect(onSave).toHaveBeenCalledWith({ name: "Launch", description: "Ship it" }));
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
    expect(onSave).toHaveBeenCalledWith({
      title: "Write the brief",
      status: "in_progress",
      priority: "none",
      assigneeId: "",
      dueDate: "",
    }),
  );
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
