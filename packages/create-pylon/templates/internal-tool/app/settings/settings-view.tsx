"use client";

import { callFn } from "@pylonsync/react";
import { toast } from "@/components/ui/toast";
import { PageHeader } from "@/components/page-header";
import { RequireAuth } from "@/components/require-auth";
import { SignUpRules } from "@/components/settings/sign-up-rules";
import { WorkspaceNameForm } from "@/components/settings/workspace-name-form";
import { OWNERS, TEAM_DOMAINS } from "@/lib/team";
import { Workspace, type WorkspaceData } from "../workspace";

/** The workspace name, and who may sign up without an invite. */
export function SettingsView() {
  return (
    <RequireAuth>
      <Workspace pathname="/settings">{(data) => <Settings data={data} />}</Workspace>
    </RequireAuth>
  );
}

function Settings({ data }: { data: WorkspaceData }) {
  return (
    <>
      <PageHeader title="Settings" />
      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto grid max-w-2xl gap-6 px-4 py-6 md:px-5 md:py-8">
          <WorkspaceNameForm
            key={data.workspaceName}
            name={data.workspaceName}
            canEdit={data.isAdmin}
            onSave={async (workspaceName) => {
              await callFn("updateSettings", { workspaceName });
              toast("Name saved", { description: workspaceName });
            }}
          />
          <SignUpRules owners={OWNERS} domains={TEAM_DOMAINS} />
        </div>
      </div>
    </>
  );
}
