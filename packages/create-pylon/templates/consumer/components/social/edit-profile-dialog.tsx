"use client";

import { useEffect, useRef, useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import {
  BIO_MAX,
  DISPLAY_NAME_MAX,
  USERNAME_MAX,
  normalizeUsername,
  usernameProblem,
  type Profile,
} from "@/lib/social";
import { PersonAvatar } from "./person-avatar";

export interface ProfileDraft {
  username: string;
  displayName: string;
  bio: string;
  avatarUrl: string;
}

/**
 * Photo, username, name, and bio. The username is checked here and again on
 * the server. `onUploadPhoto` returns the new photo's URL.
 */
export function EditProfileDialog({
  profile,
  open,
  onOpenChange,
  onUploadPhoto,
  onSave,
}: {
  profile: Profile;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onUploadPhoto: (file: File) => Promise<string>;
  onSave: (draft: ProfileDraft) => Promise<void>;
}) {
  const input = useRef<HTMLInputElement | null>(null);
  const [username, setUsername] = useState(profile.username);
  const [displayName, setDisplayName] = useState(profile.displayName);
  const [bio, setBio] = useState(profile.bio ?? "");
  const [avatarUrl, setAvatarUrl] = useState(profile.avatarUrl ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    setUsername(profile.username);
    setDisplayName(profile.displayName);
    setBio(profile.bio ?? "");
    setAvatarUrl(profile.avatarUrl ?? "");
    setError(null);
  }, [open, profile]);

  async function pickPhoto(file: File | undefined) {
    if (!file) return;
    if (!file.type.startsWith("image/")) return setError("Choose a photo.");
    setBusy(true);
    setError(null);
    try {
      setAvatarUrl(await onUploadPhoto(file));
    } catch {
      // The caller shows the error.
    } finally {
      setBusy(false);
    }
  }

  async function save(event: FormEvent) {
    event.preventDefault();
    const next = normalizeUsername(username);
    const problem = usernameProblem(next);
    if (problem) return setError(problem);
    setBusy(true);
    setError(null);
    try {
      await onSave({ username: next, displayName, bio, avatarUrl });
      onOpenChange(false);
    } catch {
      // The form stays open with what was typed. The caller shows the error.
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={(next) => (busy ? null : onOpenChange(next))}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Edit profile</DialogTitle>
          <DialogDescription>Everyone can see your photo, username, name, and bio.</DialogDescription>
        </DialogHeader>
        <form onSubmit={save} className="grid gap-6">
          <FieldGroup>
            <div className="flex items-center gap-4 rounded-lg border p-3">
              <PersonAvatar profile={{ ...profile, avatarUrl }} size="md" />
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm font-semibold">{profile.username}</p>
                <p className="truncate text-sm text-muted-foreground">{profile.displayName}</p>
              </div>
              <Input
                ref={input}
                type="file"
                accept="image/*"
                className="sr-only"
                tabIndex={-1}
                aria-hidden="true"
                onChange={(event) => void pickPhoto(event.target.files?.[0])}
              />
              <Button type="button" variant="outline" size="sm" disabled={busy} onClick={() => input.current?.click()}>
                Change photo
              </Button>
            </div>
            <Field>
              <FieldLabel htmlFor="profile-username">Username</FieldLabel>
              <Input
                id="profile-username"
                value={username}
                maxLength={USERNAME_MAX + 1}
                autoCapitalize="none"
                autoCorrect="off"
                onChange={(event) => setUsername(event.target.value)}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="profile-name">Name</FieldLabel>
              <Input
                id="profile-name"
                value={displayName}
                maxLength={DISPLAY_NAME_MAX}
                onChange={(event) => setDisplayName(event.target.value)}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="profile-bio">Bio</FieldLabel>
              <Textarea
                id="profile-bio"
                value={bio}
                maxLength={BIO_MAX}
                rows={3}
                className="resize-none"
                onChange={(event) => setBio(event.target.value)}
              />
              <FieldDescription className="text-right tabular-nums">
                {bio.length}/{BIO_MAX}
              </FieldDescription>
            </Field>
          </FieldGroup>
          {error ? (
            <Alert variant="destructive">
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          ) : null}
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={() => onOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={busy}>
              {busy ? "Saving…" : "Save"}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
