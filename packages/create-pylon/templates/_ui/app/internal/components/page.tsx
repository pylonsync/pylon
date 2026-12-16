import { type Metadata } from "@pylonsync/react";
import { ActionShowcases } from "./actions";
import { ChoiceShowcases } from "./choices";
import { DataShowcases } from "./data";
import { FeedbackShowcases } from "./feedback";
import { InputShowcases } from "./inputs";
import { MenuShowcases } from "./menus";
import { NavigationShowcases } from "./navigation";
import { OverlayShowcases } from "./overlays";
import { StructureShowcases } from "./structure";

export const metadata: Metadata = {
  title: "Components",
  robots: "noindex, nofollow",
};

// `/internal/components` shows every component in `components/ui`. Look here
// before you write UI. The files in this folder hold one group of showcases
// each. When you add a component, add a `Showcase` for it to a group and an
// entry for it to `COMPONENT_SECTIONS` in `../sections.ts`.

export default function ComponentsPage() {
  return (
    <div className="flex flex-col gap-12">
      <header className="flex flex-col gap-2">
        <h1 className="text-3xl font-semibold tracking-tight">Components</h1>
        <p className="text-sm text-muted-foreground">
          The components in <code>components/ui</code>. A page composes these
          components. Behavior comes from <code>@ui-sdk/react</code>. Styles
          come from the design tokens.
        </p>
      </header>
      <ActionShowcases />
      <InputShowcases />
      <ChoiceShowcases />
      <OverlayShowcases />
      <MenuShowcases />
      <NavigationShowcases />
      <DataShowcases />
      <FeedbackShowcases />
      <StructureShowcases />
    </div>
  );
}
