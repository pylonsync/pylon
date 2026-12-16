import { Field, FieldContent, FieldDescription, FieldLabel } from "@/components/ui/field";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import type { ProjectRow } from "@/lib/agency";

export type ProjectDraft = {
  title: string;
  client: string;
  summary: string;
  year: string;
  tags: string;
  selected: boolean;
  published: boolean;
  order: string;
  challenge: string;
  approach: string;
  outcome: string;
  liveUrl: string;
};

export function draftFrom(project: ProjectRow | null, nextOrder: number): ProjectDraft {
  return {
    title: project?.title ?? "",
    client: project?.client ?? "",
    summary: project?.summary ?? "",
    year: project?.year ?? "",
    tags: project?.tags ?? "",
    selected: project?.selected ?? false,
    published: project?.published ?? true,
    order: String(project?.order ?? nextOrder),
    challenge: project?.challenge ?? "",
    approach: project?.approach ?? "",
    outcome: project?.outcome ?? "",
    liveUrl: project?.liveUrl ?? "",
  };
}

type FieldsProps = {
  draft: ProjectDraft;
  set: <K extends keyof ProjectDraft>(key: K, value: ProjectDraft[K]) => void;
};

const STORY = [
  { key: "challenge", label: "The challenge" },
  { key: "approach", label: "Our approach" },
  { key: "outcome", label: "The outcome" },
] as const;

/** The three story sections on the case study page. */
export function ProjectStoryFields({ draft, set }: FieldsProps) {
  return STORY.map(({ key, label }) => (
    <Field key={key}>
      <FieldLabel htmlFor={`project-${key}`}>{label}</FieldLabel>
      <Textarea
        id={`project-${key}`}
        rows={3}
        value={draft[key]}
        onChange={(event) => set(key, event.target.value)}
      />
    </Field>
  ));
}

const FLAGS = [
  { key: "published", label: "Published", description: "A draft does not show on the site." },
  { key: "selected", label: "Feature on the homepage", description: "Featured projects show in Selected work." },
] as const;

/** The published and featured switches. */
export function ProjectFlagFields({ draft, set }: FieldsProps) {
  return FLAGS.map(({ key, label, description }) => (
    <Field key={key} orientation="horizontal">
      <FieldContent>
        <FieldLabel htmlFor={`project-${key}`}>{label}</FieldLabel>
        <FieldDescription>{description}</FieldDescription>
      </FieldContent>
      <Switch
        id={`project-${key}`}
        checked={draft[key]}
        onCheckedChange={(checked: boolean) => set(key, checked)}
      />
    </Field>
  ));
}
