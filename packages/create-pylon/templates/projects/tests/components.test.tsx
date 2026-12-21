import { afterEach, describe, expect, test } from "bun:test";
import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { TaskBoard } from "../components/task-board";
import { LogTimeForm, parseSignedDuration } from "../components/log-time-form";
import { TaskForm, type TaskDraft } from "../components/task-form";
import { TaskSheet } from "../components/task-sheet";
import { ProjectForm, hoursText, parseBudget, type ProjectDraft } from "../components/project-form";
import { BudgetBar } from "../components/budget-bar";
import { ProjectsTable } from "../components/projects-table";
import { ProjectActions } from "../components/project-actions";
import { RecordDialog } from "../components/record-dialog";
import { ProjectDialog } from "../components/project-dialog";
import { TimeEntries } from "../components/time-entries";
import { DueDate } from "../components/due-date";
import type { Task, TimeEntry } from "../lib/work";

afterEach(cleanup);

// Tier 2: components. No mocking needed: they take data as props and report
// changes through callbacks, because the container owns `db`.

const tasks: Task[] = [
  { id: "t1", projectId: "p1", title: "Dispatcher board UI", status: "doing", assigneeId: "u1" },
  { id: "t2", projectId: "p1", title: "Weekly report", status: "todo", assigneeId: "u2" },
];

const noName = () => null;
const noMinutes = () => 0;
const members = [
  { value: "u1", label: "Alice Brown" },
  { value: "u2", label: "Andrew Baker" },
];

function dataTransfer() {
  const data = new Map<string, string>();
  return {
    setData: (k: string, v: string) => data.set(k, v),
    getData: (k: string) => data.get(k) ?? "",
    effectAllowed: "",
    dropEffect: "",
  };
}

async function submit(name: RegExp) {
  await act(async () => {
    fireEvent.click(screen.getByRole("button", { name }));
  });
}

describe("TaskBoard", () => {
  test("renders every column", () => {
    render(
      <TaskBoard tasks={tasks} assigneeName={noName} minutesFor={noMinutes} onMove={() => {}} onOpen={() => {}} />,
    );
    for (const label of ["To do", "In progress", "Review", "Done"]) {
      expect(screen.getByLabelText(label)).toBeDefined();
    }
  });

  test("dropping on another column reports the move", () => {
    const moves: Array<[string, string]> = [];
    render(
      <TaskBoard
        tasks={tasks}
        assigneeName={noName}
        minutesFor={noMinutes}
        onMove={(id, status) => moves.push([id, status])}
        onOpen={() => {}}
      />,
    );
    const transfer = dataTransfer();
    fireEvent.dragStart(screen.getByText("Weekly report"), { dataTransfer: transfer });
    fireEvent.drop(screen.getByLabelText("Done"), { dataTransfer: transfer });
    expect(moves).toEqual([["t2", "done"]]);
  });

  test("dropping back on the same column writes nothing", () => {
    const moves: unknown[] = [];
    render(
      <TaskBoard tasks={tasks} assigneeName={noName} minutesFor={noMinutes} onMove={() => moves.push(1)} onOpen={() => {}} />,
    );
    const transfer = dataTransfer();
    fireEvent.dragStart(screen.getByText("Weekly report"), { dataTransfer: transfer });
    fireEvent.drop(screen.getByLabelText("To do"), { dataTransfer: transfer });
    expect(moves).toEqual([]);
  });

  test("shows a column's logged total", () => {
    render(
      <TaskBoard
        tasks={tasks}
        assigneeName={noName}
        minutesFor={(id) => (id === "t1" ? 600 : 0)}
        onMove={() => {}}
        onOpen={() => {}}
      />,
    );
    expect(within(screen.getByLabelText("In progress")).getAllByText("10h").length).toBeGreaterThan(0);
  });

  test("flags a card that has blown its estimate", () => {
    // Showing "3h / 8h" on every card is noise; an overrun is worth seeing.
    render(
      <TaskBoard
        tasks={[{ ...tasks[0], estimateMinutes: 120 }]}
        assigneeName={noName}
        minutesFor={() => 300}
        onMove={() => {}}
        onOpen={() => {}}
      />,
    );
    expect(screen.getByText("5h / 2h")).toBeDefined();
  });

  test("opening a card reports the task id", () => {
    const opened: string[] = [];
    render(
      <TaskBoard tasks={tasks} assigneeName={noName} minutesFor={noMinutes} onMove={() => {}} onOpen={(id) => opened.push(id)} />,
    );
    fireEvent.click(screen.getByText("Dispatcher board UI"));
    expect(opened).toEqual(["t1"]);
  });

  test("shows the full assignee name on a card", () => {
    const names: Record<string, string> = { u1: "Alice Brown", u2: "Andrew Baker" };
    render(
      <TaskBoard
        tasks={tasks}
        assigneeName={(id) => names[id ?? ""] ?? null}
        minutesFor={noMinutes}
        onMove={() => {}}
        onOpen={() => {}}
      />,
    );
    expect(screen.getByText("Alice Brown")).toBeDefined();
    expect(screen.getByText("Andrew Baker")).toBeDefined();
  });
});

describe("LogTimeForm", () => {
  test("accepts the formats people actually type", async () => {
    const logged: number[] = [];
    render(<LogTimeForm onLog={(minutes) => void logged.push(minutes)} />);
    fireEvent.change(screen.getByLabelText("Time"), { target: { value: "1h30" } });
    await submit(/log time/i);
    expect(logged).toEqual([90]);
  });

  test("previews what it parsed, so a typo is visible before submitting", () => {
    render(<LogTimeForm onLog={() => {}} />);
    fireEvent.change(screen.getByLabelText("Time"), { target: { value: "90" } });
    expect(screen.getByText("1h 30m")).toBeDefined();
  });

  test("refuses an unparseable value", async () => {
    const logged: number[] = [];
    render(<LogTimeForm onLog={(m) => void logged.push(m)} />);
    fireEvent.change(screen.getByLabelText("Time"), { target: { value: "soon" } });
    await submit(/log time/i);
    expect(logged).toEqual([]);
    expect(screen.getByText(/type 90/i)).toBeDefined();
  });

  test("refuses more than a day", async () => {
    // A typo on a timesheet becomes a typo on an invoice.
    const logged: number[] = [];
    render(<LogTimeForm onLog={(m) => void logged.push(m)} />);
    fireEvent.change(screen.getByLabelText("Time"), { target: { value: "30h" } });
    await submit(/log time/i);
    expect(logged).toEqual([]);
  });

  test("a leading minus logs a correction", async () => {
    const logged: number[] = [];
    render(<LogTimeForm onLog={(m) => void logged.push(m)} />);
    fireEvent.change(screen.getByLabelText("Time"), { target: { value: "-30m" } });
    expect(screen.getByText(/A correction of −30m/)).toBeDefined();
    await submit(/log time/i);
    expect(logged).toEqual([-30]);
    expect(parseSignedDuration("−1h")).toBe(-60);
  });

  test("clears after a log, and keeps the value when the server refuses", async () => {
    let refuse = true;
    render(
      <LogTimeForm
        onLog={() => {
          if (refuse) throw new Error("Task not found.");
        }}
      />,
    );
    const input = screen.getByLabelText("Time") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "45m" } });
    await submit(/log time/i);
    expect(screen.getByText("Task not found.")).toBeDefined();
    expect(input.value).toBe("45m");
    refuse = false;
    await submit(/log time/i);
    expect(input.value).toBe("");
  });
});

describe("TaskSheet", () => {
  const entries: TimeEntry[] = [
    { id: "e1", taskId: "t1", projectId: "p1", minutes: 90, userId: "u1", spentOn: "2026-01-01T10:00:00Z" },
    { id: "e2", taskId: "t1", projectId: "p1", minutes: 30, userId: "u2", note: "Review", spentOn: "2026-01-02T10:00:00Z" },
  ];

  test("shows the task, its total and each entry", () => {
    render(
      <TaskSheet
        task={{ ...tasks[0], estimateMinutes: 240 }}
        entries={entries}
        members={members}
        memberName={(id) => members.find((m) => m.value === id)?.label ?? null}
        onOpenChange={() => {}}
        onStatusChange={() => {}}
        onAssigneeChange={() => {}}
        onLog={() => {}}
      />,
    );
    expect(screen.getByRole("dialog")).toBeDefined();
    expect(screen.getByText("Dispatcher board UI")).toBeDefined();
    expect(screen.getByText("2h logged of 4h estimated")).toBeDefined();
    const list = screen.getByRole("list", { name: "Time logged" });
    expect(within(list).getAllByRole("listitem").length).toBe(2);
    expect(within(list).getByText("Review")).toBeDefined();
  });

  test("is closed with no task", () => {
    render(
      <TaskSheet
        task={null}
        entries={[]}
        members={members}
        memberName={noName}
        onOpenChange={() => {}}
        onStatusChange={() => {}}
        onAssigneeChange={() => {}}
        onLog={() => {}}
      />,
    );
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("TaskForm", () => {
  test("submits the title, status and estimate", async () => {
    const created: TaskDraft[] = [];
    render(<TaskForm members={members} onSubmit={(d) => void created.push(d)} onCancel={() => {}} />);
    fireEvent.change(screen.getByLabelText("Title"), { target: { value: " Route import " } });
    fireEvent.change(screen.getByLabelText("Estimate"), { target: { value: "2h30" } });
    await submit(/add task/i);
    expect(created).toEqual([{ title: "Route import", status: "todo", assigneeId: null, estimateMinutes: 150 }]);
  });

  test("needs a title", async () => {
    const created: TaskDraft[] = [];
    render(<TaskForm members={members} onSubmit={(d) => void created.push(d)} onCancel={() => {}} />);
    await submit(/add task/i);
    expect(created).toEqual([]);
  });
});

describe("ProjectDialog", () => {
  test("shows the new project's values when the page moves to another project", () => {
    // The page keeps the dialog mounted across ⌘K navigation. The form must
    // not keep the first project's values and then save them to the second.
    const a = { id: "a", name: "Portal A", status: "active", budgetMinutes: 600 };
    const b = { id: "b", name: "Portal B", status: "active", budgetMinutes: 1200 };
    const dialog = (project: typeof a) => (
      <ProjectDialog open project={project} clients={[]} onOpenChange={() => {}} onSave={() => {}} />
    );
    const view = render(dialog(a));
    view.rerender(dialog(b));
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Portal B");
    expect((screen.getByLabelText("Budget") as HTMLInputElement).value).toBe("20h");
  });
});

describe("TimeEntries", () => {
  test("names a removed teammate from the entry", () => {
    const entries: TimeEntry[] = [
      { id: "e1", taskId: "t1", projectId: "p1", minutes: 30, userId: "gone", authorName: "Dana Lee" },
    ];
    render(<TimeEntries entries={entries} memberName={() => null} />);
    expect(screen.getByText("Dana Lee")).toBeDefined();
  });
});

describe("DueDate", () => {
  test("shows the stored day in every time zone", () => {
    const zone = process.env.TZ;
    try {
      for (const tz of ["America/Chicago", "Asia/Tokyo", "Pacific/Honolulu"]) {
        process.env.TZ = tz;
        const { container, unmount } = render(<DueDate value="2026-12-18" />);
        expect(container.textContent).toBe("Dec 18");
        unmount();
      }
    } finally {
      process.env.TZ = zone;
    }
  });
});

describe("ProjectForm", () => {
  test("an edit sends only the fields the person changed", async () => {
    // A teammate changes the rate while this form is open. Saving a new name
    // must not write the rate the form opened with.
    const project = { id: "p1", name: "Portal", status: "active", hourlyRateCents: 15_000, dueDate: "2026-12-18" };
    const saved: Array<Partial<ProjectDraft>> = [];
    const form = (p: typeof project) => (
      <ProjectForm project={p} clients={[]} submitLabel="Save" onSubmit={(d) => void saved.push(d)} onCancel={() => {}} />
    );
    const view = render(form(project));
    view.rerender(form({ ...project, hourlyRateCents: 16_500 }));
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Portal v2" } });
    await submit(/^save$/i);
    expect(saved).toEqual([{ name: "Portal v2" }]);
  });

  test("a due date is the picked day, with no time", async () => {
    const project = { id: "p1", name: "Portal", status: "active", dueDate: "2026-12-18" };
    const saved: Array<Partial<ProjectDraft>> = [];
    render(
      <ProjectForm project={project} clients={[]} submitLabel="Save" onSubmit={(d) => void saved.push(d)} onCancel={() => {}} />,
    );
    expect(screen.getByLabelText("Due").textContent).toContain("Dec 18, 2026");
    await act(async () => {
      fireEvent.click(screen.getByLabelText("Due"));
    });
    await act(async () => {
      fireEvent.click(screen.getByText("20", { selector: "[data-slot='popover-content'] *" }));
    });
    await submit(/^save$/i);
    expect(saved).toEqual([{ dueDate: "2026-12-20" }]);
  });

  test("a bare budget number is hours, and the rate is dollars", async () => {
    const saved: ProjectDraft[] = [];
    render(
      <ProjectForm clients={[]} submitLabel="Create project" onSubmit={(d) => void saved.push(d)} onCancel={() => {}} />,
    );
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Dispatch portal" } });
    fireEvent.change(screen.getByLabelText("Budget"), { target: { value: "80" } });
    fireEvent.change(screen.getByLabelText("Hourly rate"), { target: { value: "165" } });
    await submit(/create project/i);
    expect(saved).toEqual([
      { name: "Dispatch portal", clientId: null, budgetMinutes: 4800, hourlyRateCents: 16_500, dueDate: null },
    ]);
  });

  test("an edit shows the budget in hours, never days", () => {
    render(
      <ProjectForm
        project={{ id: "p1", name: "Portal", status: "active", budgetMinutes: 4800 }}
        clients={[]}
        submitLabel="Save"
        onSubmit={() => {}}
        onCancel={() => {}}
      />,
    );
    expect((screen.getByLabelText("Budget") as HTMLInputElement).value).toBe("80h");
    expect(hoursText(750)).toBe("12h30");
    expect(parseBudget("12h30")).toBe(750);
  });
});

describe("ProjectsTable", () => {
  const projects = [
    { id: "p1", name: "Dispatch portal", status: "active", clientId: "c1", budgetMinutes: 600, dueDate: "2026-12-20T18:00:00.000Z" },
  ];

  test("a row opens its project, and shows client, progress and budget", () => {
    const opened: string[] = [];
    render(
      <ProjectsTable
        projects={projects}
        tasks={[...tasks, { id: "t3", projectId: "p1", title: "Ship", status: "done" }]}
        loggedMinutes={new Map([["p1", 300]])}
        clientName={(id) => (id === "c1" ? "Northwind Logistics" : null)}
        empty={null}
        onOpen={(project) => opened.push(project.id)}
        actions={() => null}
      />,
    );
    fireEvent.click(screen.getByText("Dispatch portal"));
    expect(opened).toEqual(["p1"]);
    expect(screen.getAllByText("Northwind Logistics").length).toBeGreaterThan(0);
    expect(screen.getByText("1/3")).toBeDefined();
    expect(screen.getByText("5h / 10h")).toBeDefined();
  });

  test("the row menu sets the status without opening the row", async () => {
    const opened: string[] = [];
    const statuses: string[] = [];
    render(
      <ProjectsTable
        projects={projects}
        tasks={[]}
        loggedMinutes={new Map()}
        clientName={() => null}
        empty={null}
        onOpen={(project) => opened.push(project.id)}
        actions={(project) => (
          <ProjectActions
            name={project.name}
            status={project.status}
            onEdit={() => {}}
            onStatusChange={(status) => statuses.push(status)}
          />
        )}
      />,
    );
    await act(async () => {
      fireEvent.click(screen.getByRole("button", { name: "Actions for Dispatch portal" }));
    });
    await act(async () => {
      fireEvent.click(screen.getByRole("menuitemradio", { name: "Paused" }));
    });
    expect(statuses).toEqual(["paused"]);
    expect(opened).toEqual([]);
  });
});

describe("RecordDialog", () => {
  test("an edit starts from the saved values", async () => {
    const saved: Array<Record<string, string>> = [];
    render(
      <RecordDialog
        open
        title="Edit client"
        submitLabel="Save changes"
        fields={[{ name: "name", label: "Name", required: true }]}
        initial={{ name: "Northwind" }}
        onOpenChange={() => {}}
        onCreate={(values) => void saved.push(values)}
      />,
    );
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Northwind");
    await submit(/save changes/i);
    expect(saved).toEqual([{ name: "Northwind" }]);
  });

  test("a failed save keeps the dialog open with what was typed", async () => {
    const closes: boolean[] = [];
    render(
      <RecordDialog
        open
        title="New client"
        submitLabel="Create client"
        fields={[{ name: "name", label: "Name", required: true }]}
        onOpenChange={(open) => closes.push(open)}
        onCreate={async () => {
          throw new Error("Network error");
        }}
      />,
    );
    fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Acme" } });
    await submit(/create client/i);
    expect(closes).toEqual([]);
    expect((screen.getByLabelText("Name") as HTMLInputElement).value).toBe("Acme");
  });
});

describe("BudgetBar", () => {
  test("calls out an overrun with the amount", () => {
    render(<BudgetBar budgetMinutes={2400} loggedMinutes={2760} />);
    expect(screen.getByText(/over budget by 6h/i)).toBeDefined();
  });

  test("shows billable value when there's a rate", () => {
    render(<BudgetBar budgetMinutes={2400} loggedMinutes={600} hourlyRateCents={16_500} />);
    expect(screen.getByText(/\$1,650\.00 billable/)).toBeDefined();
  });

  test("says so when there's no budget rather than drawing an empty bar", () => {
    render(<BudgetBar budgetMinutes={0} loggedMinutes={600} />);
    expect(screen.getByText("No budget set")).toBeDefined();
  });
});
