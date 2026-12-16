"use client";

import { useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { OptionSelect } from "@/components/option-select";
import { isEmailAddress } from "@/lib/agency";

export type InquiryDraft = {
  name: string;
  email: string;
  company?: string;
  projectType?: string;
  budget?: string;
  message?: string;
};

/**
 * The public "start a project" form. It checks the name and the email, then
 * hands the draft to `onSubmit`. A rejected promise shows its message above
 * the button; a resolved one shows `confirmation`.
 */
export function ContactForm({
  projectTypes,
  budgets,
  confirmation,
  disabled = false,
  bookedOut,
  onSubmit,
}: {
  projectTypes: string[];
  budgets: string[];
  confirmation: string;
  /** True until the visitor's session is ready. */
  disabled?: boolean;
  /** The booking window when every slot is taken. */
  bookedOut?: { period?: string };
  onSubmit: (draft: InquiryDraft) => Promise<void>;
}) {
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [company, setCompany] = useState("");
  const [projectType, setProjectType] = useState("");
  const [budget, setBudget] = useState("");
  const [message, setMessage] = useState("");
  const [state, setState] = useState<"idle" | "sending" | "done">("idle");
  const [error, setError] = useState<string | null>(null);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (state === "sending") return;
    if (!name.trim() || !email.trim()) return setError("Enter your name and your email.");
    if (!isEmailAddress(email.trim())) return setError("Enter a valid email address, such as ada@example.com.");
    setState("sending");
    setError(null);
    try {
      await onSubmit({
        name: name.trim(),
        email: email.trim(),
        company: company.trim() || undefined,
        projectType: projectType || undefined,
        budget: budget || undefined,
        message: message.trim() || undefined,
      });
      setState("done");
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : "The inquiry did not send. Try again.");
      setState("idle");
    }
  }

  if (state === "done") {
    return (
      <div role="status" className="border-t border-ink pt-6">
        <p className="font-display text-3xl leading-tight text-ink">Sent.</p>
        <p className="mt-2 text-[15px] leading-relaxed text-muted-foreground">{confirmation}</p>
      </div>
    );
  }

  const options = (values: string[]) => values.map((value) => ({ value, label: value }));

  return (
    <form onSubmit={submit} noValidate>
      <FieldGroup>
        {bookedOut ? (
          <Alert>
            <AlertDescription>
              We are fully booked{bookedOut.period ? ` through ${bookedOut.period}` : ""}. Send a note anyway. We will
              write when a slot opens.
            </AlertDescription>
          </Alert>
        ) : null}
        <div className="grid gap-5 sm:grid-cols-2">
          <Field>
            <FieldLabel htmlFor="inquiry-name">Name</FieldLabel>
            <Input
              id="inquiry-name"
              value={name}
              required
              autoComplete="name"
              disabled={disabled}
              className="bg-background"
              onChange={(event) => setName(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="inquiry-email">Email</FieldLabel>
            <Input
              id="inquiry-email"
              type="email"
              value={email}
              required
              autoComplete="email"
              disabled={disabled}
              className="bg-background"
              onChange={(event) => setEmail(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="inquiry-company">Company</FieldLabel>
            <Input
              id="inquiry-company"
              value={company}
              autoComplete="organization"
              disabled={disabled}
              className="bg-background"
              onChange={(event) => setCompany(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="inquiry-type">Project type</FieldLabel>
            <OptionSelect
              id="inquiry-type"
              value={projectType}
              placeholder="Choose a type"
              options={options(projectTypes)}
              triggerClassName="bg-background"
              disabled={disabled}
              clearLabel="Clear the project type"
              onValueChange={setProjectType}
            />
          </Field>
        </div>
        <Field>
          <FieldLabel htmlFor="inquiry-budget">Budget</FieldLabel>
          <OptionSelect
            id="inquiry-budget"
            value={budget}
            placeholder="Choose a budget"
            options={options(budgets)}
            triggerClassName="bg-background"
            disabled={disabled}
            clearLabel="Clear the budget"
            onValueChange={setBudget}
          />
        </Field>
        <Field>
          <FieldLabel htmlFor="inquiry-message">What are you building?</FieldLabel>
          <Textarea
            id="inquiry-message"
            rows={4}
            value={message}
            disabled={disabled}
            placeholder="Tell us about the project and the timeline in one or two sentences."
            className="bg-background"
            onChange={(event) => setMessage(event.target.value)}
          />
        </Field>
        {error ? (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : null}
        <Button type="submit" size="lg" disabled={state === "sending" || disabled} className="w-full px-6 sm:w-auto sm:self-start">
          {state === "sending" ? "Sending…" : "Send inquiry"}
        </Button>
      </FieldGroup>
    </form>
  );
}
