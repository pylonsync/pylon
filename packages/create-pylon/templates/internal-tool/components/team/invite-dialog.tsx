"use client";

import { useEffect, useState, type FormEvent } from "react";
import { Check, Copy, UserPlus } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Field, FieldDescription, FieldError, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "@/components/ui/input-group";

/** What `inviteTeammate` reports for an address. */
export type InviteStatus = "invited" | "member" | "pending";

/**
 * The "Invite" button and its dialog. `onInvite` adds the invite and returns
 * its status; the dialog closes when a new invite is added.
 */
export function InviteDialog({
  onInvite,
}: {
  onInvite: (email: string) => Promise<InviteStatus>;
}) {
  const [open, setOpen] = useState(false);
  return (
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogTrigger render={<Button size="sm" />}>
        <UserPlus />
        Invite
      </DialogTrigger>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>Invite a teammate</DialogTitle>
          <DialogDescription>
            Only invited people can join. They sign up with this email and a code that the app sends
            to it. They join as members.
          </DialogDescription>
        </DialogHeader>
        {open ? (
          <InviteForm
            onInvite={async (email) => {
              const status = await onInvite(email);
              if (status === "invited") setOpen(false);
              return status;
            }}
            onCancel={() => setOpen(false)}
          />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

/** The invite fields. A refused or repeated invite shows its reason in place. */
export function InviteForm({
  onInvite,
  onCancel,
}: {
  onInvite: (email: string) => Promise<InviteStatus>;
  onCancel: () => void;
}) {
  const [email, setEmail] = useState("");
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(event: FormEvent) {
    event.preventDefault();
    setPending(true);
    setError(null);
    try {
      const status = await onInvite(email);
      const address = email.trim().toLowerCase();
      if (status === "member") setError(`${address} is already on the team.`);
      if (status === "pending") setError(`${address} is already invited.`);
    } catch (err) {
      setError(err instanceof Error ? err.message : "The invite failed. Try again.");
    } finally {
      setPending(false);
    }
  }

  return (
    <form onSubmit={submit} className="grid gap-6">
      <FieldGroup>
        <Field data-invalid={error ? true : undefined}>
          <FieldLabel htmlFor="invite-email">Email</FieldLabel>
          <Input
            id="invite-email"
            type="email"
            autoFocus
            required
            autoComplete="off"
            placeholder="sam@company.com"
            aria-invalid={error ? true : undefined}
            value={email}
            onChange={(event) => setEmail(event.target.value)}
          />
          {error ? <FieldError>{error}</FieldError> : null}
        </Field>
        <SignInLinkField />
      </FieldGroup>
      <div className="flex justify-end gap-2">
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
        <Button type="submit" disabled={pending}>
          {pending ? "Inviting…" : "Send invite"}
        </Button>
      </div>
    </form>
  );
}

/** The address to send an invited person. The app sends no invite email. */
function SignInLinkField() {
  const [origin, setOrigin] = useState("");
  const [copied, setCopied] = useState(false);
  useEffect(() => setOrigin(window.location.origin), []);
  if (!origin) return null;
  return (
    <Field>
      <FieldLabel htmlFor="invite-link">Sign-in link</FieldLabel>
      <InputGroup>
        <InputGroupInput id="invite-link" readOnly value={origin} className="font-mono text-xs" />
        <InputGroupAddon align="inline-end">
          <InputGroupButton
            aria-label={copied ? "Copied" : "Copy the link"}
            onClick={() => {
              void navigator.clipboard.writeText(origin).then(() => {
                setCopied(true);
                setTimeout(() => setCopied(false), 1500);
              });
            }}
          >
            {copied ? <Check /> : <Copy />}
          </InputGroupButton>
        </InputGroupAddon>
      </InputGroup>
      <FieldDescription>Send this link to the person you invite.</FieldDescription>
    </Field>
  );
}
