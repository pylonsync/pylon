import type { Project } from "@/app/dashboard/projects-client";
import type { ShellProject } from "@/components/dashboard-shell";
import { planSampleWorkspace } from "./sample-workspace";
import { isoDay, type TaskRow } from "./tasks";

// Fixtures for `/internal/stress`, the dev-only page that renders the
// dashboard with each data set below. Each value is one a real workspace can
// hold: the limits come from createProject (name 80), createTask (title 200),
// and updateProfile (display name 60). A project description has no limit.

export const DATASETS = ["demo", "worst", "empty", "one", "huge"] as const;
export type Dataset = (typeof DATASETS)[number];

export const DATASET_LABEL: Record<Dataset, string> = {
  demo: "Demo",
  worst: "Worst case",
  empty: "Empty",
  one: "One",
  huge: "1,000 rows",
};

export function isDataset(value: unknown): value is Dataset {
  return typeof value === "string" && (DATASETS as readonly string[]).includes(value);
}

export interface StressData {
  userId: string;
  userName: string;
  userEmail: string;
  orgName: string;
  memberCount: number;
  plan: string;
  projects: Project[];
  tasks: TaskRow[];
}

const ORG = "stress-org";
const ME = "stress-me";

function row(project: Omit<Project, "orgId" | "createdAt">, createdAt: string): Project {
  return { orgId: ORG, createdAt, ...project };
}

let seq = 0;
function task(t: Omit<TaskRow, "orgId" | "id" | "createdAt">): TaskRow {
  seq += 1;
  return { orgId: ORG, id: `stress-task-${seq}`, createdAt: "2026-01-01T00:00:00.000Z", ...t };
}

function demo(today: Date): StressData {
  const members = [
    { userId: ME, name: "Dana Reyes" },
    { userId: "stress-m2", name: "Sam Lee" },
    { userId: "stress-m3", name: "Priya Nair" },
    { userId: "stress-m4", name: "Tom Becker" },
  ];
  const planned = planSampleWorkspace(members, today);
  const projects: Project[] = [];
  const tasks: TaskRow[] = [];
  planned.forEach((p, i) => {
    const id = `stress-demo-${i}`;
    projects.push(row({ id, name: p.name, description: p.description, status: p.status }, `2026-0${i + 1}-01T00:00:00.000Z`));
    for (const t of p.tasks) tasks.push(task({ projectId: id, ...t }));
  });
  return {
    userId: ME,
    userName: "Dana Reyes",
    userEmail: "dana@acme.com",
    orgName: "Acme",
    memberCount: 4,
    plan: "free",
    projects,
    tasks,
  };
}

function worst(today: Date): StressData {
  const day = (offset: number) => isoDay(new Date(today.getTime() + offset * 86_400_000));
  const p1 = "stress-worst-1";
  const p2 = "stress-worst-2";
  const p3 = "stress-worst-3";
  const p4 = "stress-worst-4";
  const p5 = "stress-worst-5";
  const projects: Project[] = [
    row(
      {
        id: p1,
        // 80 characters, the createProject limit.
        name: "Northwind Industries Holdings: Q3 compliance migrations and vendor consolidation",
        description:
          "Move every vendor contract into the new compliance system before the audit, consolidate the three regional procurement teams, and retire the legacy spreadsheet that finance still exports every Friday. See https://northwind-industries-holdings.example.com/compliance/2026/q3/vendor-consolidation-plan-final-v12.pdf for the full plan.",
        status: "active",
      },
      "2026-06-01T00:00:00.000Z",
    ),
    row({ id: p2, name: "Q", description: null, status: "active" }, "2026-05-01T00:00:00.000Z"),
    row({ id: p3, name: "🚀 Launch", description: "", status: "active" }, "2026-04-01T00:00:00.000Z"),
    row({ id: p4, name: "Kế hoạch tiếp thị quý ba cho thị trường Việt Nam", description: "Bản địa hóa trang web và email.", status: "active" }, "2026-03-01T00:00:00.000Z"),
    row({ id: p5, name: "ウェブサイトの日本語ローカライズ", description: "翻訳とレビュー", status: "archived" }, "2026-02-01T00:00:00.000Z"),
  ];
  const ola = { assigneeId: ME, assigneeName: "Aleksandra Wiśniewska-Kowalczyk" };
  const bart = { assigneeId: "stress-bart", assigneeName: "Bartholomew Fitzgerald-Montgomery III" };
  const jo = { assigneeId: "stress-jo", assigneeName: "Jo" };
  const emoji = { assigneeId: "stress-emoji", assigneeName: "🙂 Sam" };
  const nameless = { assigneeId: "stress-nameless", assigneeName: null };
  const tasks: TaskRow[] = [
    task({
      projectId: p1,
      // 200 characters, the createTask limit.
      title:
        "Reconcile the vendor master list against the procurement export, flag every supplier whose tax ID, remittance address, or bank details differ between the two systems, and send the diff to finance now.",
      status: "in_progress",
      priority: "urgent",
      dueDate: day(-400),
      ...ola,
    }),
    task({
      projectId: p1,
      title: "Fix the redirect for https://northwind-industries-holdings.example.com/en-us/products/enterprise/compliance/overview?utm_source=newsletter",
      status: "todo",
      priority: "high",
      dueDate: day(0),
      ...bart,
    }),
    task({ projectId: p1, title: "x", status: "todo", priority: "none", dueDate: null, ...jo }),
    task({ projectId: p1, title: "Email bartholomew.fitzgerald@northwind-industries-holdings.example.com", status: "in_review", priority: "medium", dueDate: day(1), ...emoji }),
    task({ projectId: p1, title: "Sign the renewal", status: "todo", priority: "low", dueDate: "2099-12-31", ...nameless }),
    task({ projectId: p1, title: "Archive the 2019 contracts", status: "done", priority: "medium", dueDate: "2019-03-04", completedAt: "2019-03-04T16:00:00.000Z", ...ola }),
    task({ projectId: p2, title: "Ship", status: "in_progress", priority: "urgent", dueDate: day(2), ...jo }),
    task({ projectId: p3, title: "🎉🎉🎉", status: "done", priority: "none", dueDate: day(-1), completedAt: `${day(-1)}T16:00:00.000Z`, ...emoji }),
    task({ projectId: p4, title: "Dịch trang giá và kiểm tra dấu thanh điệu trên tiêu đề", status: "todo", priority: "high", dueDate: day(5), ...bart }),
    task({ projectId: p5, title: "用語集を作成する", status: "done", priority: "low", dueDate: day(-30), completedAt: `${day(-30)}T16:00:00.000Z`, ...jo }),
  ];
  return {
    userId: ME,
    userName: "Aleksandra Wiśniewska-Kowalczyk",
    userEmail: "aleksandra.wisniewska-kowalczyk@northwind-industries-holdings.example.com",
    orgName: "Northwind Industries Holdings International",
    memberCount: 1284,
    plan: "pro",
    projects,
    tasks,
  };
}

function one(today: Date): StressData {
  const id = "stress-one-1";
  return {
    userId: ME,
    userName: "Jo",
    userEmail: "jo@acme.com",
    orgName: "Jo",
    memberCount: 1,
    plan: "pro",
    projects: [row({ id, name: "Website", description: "One project.", status: "active" }, "2026-01-01T00:00:00.000Z")],
    tasks: [
      task({
        projectId: id,
        title: "Write the homepage copy",
        status: "todo",
        priority: "high",
        dueDate: isoDay(today),
        assigneeId: ME,
        assigneeName: "Jo",
      }),
    ],
  };
}

function huge(today: Date): StressData {
  const day = (offset: number) => isoDay(new Date(today.getTime() + offset * 86_400_000));
  const statuses = ["todo", "in_progress", "in_review", "done"] as const;
  const priorities = ["urgent", "high", "medium", "low", "none"] as const;
  const projects: Project[] = [];
  const tasks: TaskRow[] = [];
  for (let p = 0; p < 40; p++) {
    const id = `stress-huge-${p}`;
    projects.push(row({ id, name: `Client account ${p + 1}`, description: `Retainer work for client ${p + 1}.`, status: p % 8 === 7 ? "archived" : "active" }, `2026-01-01T00:00:${String(p).padStart(2, "0")}.000Z`));
  }
  for (let i = 0; i < 1000; i++) {
    const status = statuses[i % 4];
    tasks.push(
      task({
        projectId: "stress-huge-0",
        title: `Task ${i + 1}: review the change request`,
        status,
        priority: priorities[i % 5],
        dueDate: day((i % 60) - 20),
        completedAt: status === "done" ? `${day(-(i % 7))}T16:00:00.000Z` : null,
        assigneeId: `stress-member-${i % 12}`,
        assigneeName: `Member ${(i % 12) + 1}`,
      }),
    );
  }
  return {
    userId: ME,
    userName: "Dana Reyes",
    userEmail: "dana@acme.com",
    orgName: "Acme",
    memberCount: 48,
    plan: "pro",
    projects,
    tasks,
  };
}

export function stressData(dataset: Dataset, today: Date): StressData {
  seq = 0;
  switch (dataset) {
    case "demo":
      return demo(today);
    case "worst":
      return worst(today);
    case "one":
      return one(today);
    case "huge":
      return huge(today);
    case "empty":
      return { ...demo(today), projects: [], tasks: [] };
  }
}

export function shellProjects(data: StressData): ShellProject[] {
  return data.projects.map((p) => ({ id: p.id, orgId: p.orgId, name: p.name, status: p.status }));
}
