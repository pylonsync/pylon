"use client";

import { useState } from "react";
import { Link } from "@pylonsync/react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { formatCount, formatDate } from "@/lib/format";
import { MAX_NAME } from "@/lib/names";
import { isManager, roleLabel, type AccountInfo, type OrgInfo } from "@/lib/workspace";
import { PasswordDialog } from "./password-dialog";
import { SettingRow } from "./setting-row";
import { TextFieldDialog } from "./text-field-dialog";
import { TypeToConfirmDialog } from "./type-to-confirm-dialog";

type Open = "rename" | "name" | "password" | "delete-workspace" | "delete-account" | null;

/**
 * Workspace and account settings. Each change opens a dialog. It renders from
 * props; `app/dashboard/settings-view.tsx` runs the writes.
 */
export function SettingsPage({
  org,
  role,
  memberCount,
  me,
  onRename,
  onSaveName,
  onChangePassword,
  onDeleteWorkspace,
  onDeleteAccount,
}: {
  org: OrgInfo;
  role: string;
  memberCount: number;
  me: AccountInfo | null;
  onRename: (name: string) => Promise<void>;
  onSaveName: (name: string) => Promise<void>;
  onChangePassword: (current: string, next: string) => Promise<void>;
  onDeleteWorkspace: () => Promise<void>;
  onDeleteAccount: () => Promise<void>;
}) {
  const [open, setOpen] = useState<Open>(null);
  const dialog = (name: Exclude<Open, null>) => ({
    open: open === name,
    onOpenChange: (next: boolean) => setOpen(next ? name : null),
  });
  const canManage = isManager(role);
  const isOwner = role === "owner";

  return (
    <div className="mx-auto max-w-2xl space-y-6">
      <Card>
        <CardHeader>
          <CardTitle>Workspace</CardTitle>
          <CardDescription>The name shows in the sidebar and in invite emails.</CardDescription>
        </CardHeader>
        <CardContent className="divide-y">
          <SettingRow
            label="Name"
            value={<span title={org.name}>{org.name}</span>}
            action={
              canManage ? (
                <Button variant="outline" size="sm" onClick={() => setOpen("rename")}>
                  Rename
                </Button>
              ) : undefined
            }
          />
          <SettingRow label="Your role" value={<Badge variant="outline">{roleLabel(role)}</Badge>} />
          <SettingRow label="Members" value={formatCount(memberCount)} />
          <SettingRow label="Created" value={formatDate(org.createdAt)} />
        </CardContent>
      </Card>

      {me ? (
        <Card>
          <CardHeader>
            <CardTitle>Your account</CardTitle>
            <CardDescription>Teammates see your display name on tasks and in Members.</CardDescription>
          </CardHeader>
          <CardContent className="divide-y">
            <SettingRow
              label="Display name"
              value={me.displayName?.trim() || <span className="font-normal text-muted-foreground">Not set</span>}
              action={
                <Button variant="outline" size="sm" onClick={() => setOpen("name")}>
                  Edit
                </Button>
              }
            />
            <SettingRow label="Email" value={<span title={me.email}>{me.email}</span>} />
            <SettingRow
              label="Password"
              value={<span className="font-normal text-muted-foreground">Used to sign in with your email</span>}
              action={
                <Button variant="outline" size="sm" onClick={() => setOpen("password")}>
                  Change
                </Button>
              }
            />
          </CardContent>
          <CardContent>
            <p className="text-xs text-muted-foreground">
              If you sign in with an email code or Google, set a password with a{" "}
              <Link href="/forgot-password" className="underline underline-offset-2 hover:text-foreground">
                reset link
              </Link>
              .
            </p>
          </CardContent>
        </Card>
      ) : null}

      <Card>
        <CardHeader>
          <CardTitle>Delete</CardTitle>
          <CardDescription>A delete removes data for good. You cannot undo it.</CardDescription>
        </CardHeader>
        <CardContent className="divide-y">
          <SettingRow
            label="Workspace"
            value={
              isOwner ? (
                <span className="font-normal text-muted-foreground">Deletes its projects and members for everyone</span>
              ) : (
                <span className="font-normal text-muted-foreground">Only the owner can delete the workspace</span>
              )
            }
            action={
              isOwner ? (
                <Button variant="destructive" size="sm" onClick={() => setOpen("delete-workspace")}>
                  Delete workspace
                </Button>
              ) : undefined
            }
          />
          {me ? (
            <SettingRow
              label="Account"
              value={<span className="font-normal text-muted-foreground">Signs you out on every device</span>}
              action={
                <Button variant="destructive" size="sm" onClick={() => setOpen("delete-account")}>
                  Delete account
                </Button>
              }
            />
          ) : null}
        </CardContent>
      </Card>

      <TextFieldDialog
        {...dialog("rename")}
        title="Rename workspace"
        description="Everyone in the workspace sees the new name."
        label="Name"
        value={org.name}
        maxLength={80}
        onSave={onRename}
      />
      {me ? (
        <TextFieldDialog
          {...dialog("name")}
          title="Edit display name"
          description="Teammates see this name on tasks and in Members."
          label="Display name"
          value={me.displayName ?? ""}
          placeholder="Dana Reyes"
          maxLength={MAX_NAME}
          autoComplete="name"
          onSave={onSaveName}
        />
      ) : null}
      <PasswordDialog {...dialog("password")} onChangePassword={onChangePassword} />
      <TypeToConfirmDialog
        {...dialog("delete-workspace")}
        title={`Delete ${org.name}?`}
        description="This deletes the workspace, its projects, and its tasks for every member. A subscription that is set to cancel ends now. You cannot undo this."
        phrase={org.name}
        confirmLabel="Delete workspace"
        onConfirm={onDeleteWorkspace}
      />
      {me ? (
        <TypeToConfirmDialog
          {...dialog("delete-account")}
          title="Delete your account?"
          description="This deletes your account and signs you out on every device. First delete each workspace you own, or make another member its owner."
          phrase={me.email}
          confirmLabel="Delete account"
          onConfirm={onDeleteAccount}
        />
      ) : null}
    </div>
  );
}
