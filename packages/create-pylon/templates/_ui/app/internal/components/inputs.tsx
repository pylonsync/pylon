"use client";

import { CopyIcon, MailIcon, SearchIcon, SendIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Field,
  FieldContent,
  FieldDescription,
  FieldError,
  FieldGroup,
  FieldLabel,
  FieldLegend,
  FieldSeparator,
  FieldSet,
  FieldTitle,
} from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
  InputGroupText,
  InputGroupTextarea,
} from "@/components/ui/input-group";
import {
  InputOTP,
  InputOTPGroup,
  InputOTPSeparator,
  InputOTPSlot,
} from "@/components/ui/input-otp";
import { Label } from "@/components/ui/label";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { Example, Showcase } from "../showcase";

/** Text entry: inputs, input groups, form fields and one-time codes. */
export function InputShowcases() {
  return (
    <>
      <Showcase
        id="text-fields"
        title="Input, Label and Textarea"
        source="components/ui/input.tsx, label.tsx, textarea.tsx"
        description="Use these components for text entry. Give each control a label."
      >
        <Example label="Input with a label">
          <div className="flex w-full max-w-sm flex-col gap-2">
            <Label htmlFor="showcase-email">Email</Label>
            <Input id="showcase-email" type="email" placeholder="name@company.com" />
          </div>
        </Example>
        <Example label="Types">
          <Input aria-label="Password" type="password" defaultValue="hunter22" className="max-w-48" />
          <Input aria-label="Amount" type="number" defaultValue="1250" className="max-w-32" />
          <Input aria-label="File" type="file" className="max-w-64" />
        </Example>
        <Example label="Disabled and invalid">
          <Input aria-label="Account ID" disabled defaultValue="acct_4821" className="max-w-48" />
          <Input
            aria-label="Phone"
            aria-invalid
            defaultValue="555-01"
            className="max-w-48"
          />
        </Example>
        <Example label="Textarea">
          <div className="flex w-full max-w-sm flex-col gap-2">
            <Label htmlFor="showcase-notes">Notes</Label>
            <Textarea id="showcase-notes" placeholder="Write a note about the deal" />
          </div>
        </Example>
      </Showcase>

      <Showcase
        id="input-group"
        title="Input group"
        source="components/ui/input-group.tsx"
        description="Use an input group to put an icon, text or a button inside an input."
      >
        <Example label="With an icon">
          <InputGroup className="max-w-sm">
            <InputGroupInput placeholder="Search customers" aria-label="Search customers" />
            <InputGroupAddon>
              <SearchIcon />
            </InputGroupAddon>
          </InputGroup>
        </Example>
        <Example label="With text">
          <InputGroup className="max-w-sm">
            <InputGroupAddon>
              <InputGroupText>https://</InputGroupText>
            </InputGroupAddon>
            <InputGroupInput aria-label="Website" defaultValue="acme" />
            <InputGroupAddon align="inline-end">
              <InputGroupText>.com</InputGroupText>
            </InputGroupAddon>
          </InputGroup>
        </Example>
        <Example label="With a button">
          <InputGroup className="max-w-sm">
            <InputGroupInput aria-label="Invite link" readOnly defaultValue="app.example.com/i/8f2k" />
            <InputGroupAddon align="inline-end">
              <InputGroupButton size="icon-xs" aria-label="Copy the link">
                <CopyIcon />
              </InputGroupButton>
            </InputGroupAddon>
          </InputGroup>
        </Example>
        <Example label="Loading">
          <InputGroup className="max-w-sm">
            <InputGroupInput aria-label="Email" defaultValue="dana@northwind.io" disabled />
            <InputGroupAddon align="inline-end">
              <Spinner />
            </InputGroupAddon>
          </InputGroup>
        </Example>
        <Example label="Textarea with a toolbar">
          <InputGroup className="max-w-sm">
            <InputGroupTextarea aria-label="Reply" placeholder="Write a reply" />
            <InputGroupAddon align="block-end">
              <InputGroupText>Markdown</InputGroupText>
              <InputGroupButton variant="default" size="sm" className="ml-auto">
                <SendIcon />
                Send
              </InputGroupButton>
            </InputGroupAddon>
          </InputGroup>
        </Example>
      </Showcase>

      <Showcase
        id="field"
        title="Field"
        source="components/ui/field.tsx"
        description="Use a field for each control in a form. It holds the label, the help text and the error."
      >
        <form className="w-full max-w-md" onSubmit={(event) => event.preventDefault()}>
          <FieldSet>
            <FieldLegend>Billing contact</FieldLegend>
            <FieldDescription>The invoices go to this person.</FieldDescription>
            <FieldGroup>
              <Field>
                <FieldLabel htmlFor="showcase-billing-name">Name</FieldLabel>
                <Input id="showcase-billing-name" defaultValue="Dana Whitfield" />
              </Field>
              <Field data-invalid>
                <FieldLabel htmlFor="showcase-billing-email">Email</FieldLabel>
                <InputGroup>
                  <InputGroupInput
                    id="showcase-billing-email"
                    aria-invalid
                    defaultValue="dana@northwind"
                  />
                  <InputGroupAddon>
                    <MailIcon />
                  </InputGroupAddon>
                </InputGroup>
                <FieldError>Enter a full email address.</FieldError>
              </Field>
              <FieldSeparator>Options</FieldSeparator>
              <Field orientation="horizontal">
                <Checkbox id="showcase-billing-copy" defaultChecked />
                <FieldLabel htmlFor="showcase-billing-copy">Send a copy to me</FieldLabel>
              </Field>
              <Field orientation="horizontal">
                <FieldContent>
                  <FieldTitle>Monthly statement</FieldTitle>
                  <FieldDescription>Sends a summary on the first day of the month.</FieldDescription>
                </FieldContent>
                <Switch aria-label="Monthly statement" />
              </Field>
              <Field orientation="horizontal">
                <Button type="submit">Save</Button>
                <Button type="button" variant="outline">
                  Cancel
                </Button>
              </Field>
            </FieldGroup>
          </FieldSet>
        </form>
      </Showcase>

      <Showcase
        id="input-otp"
        title="Input OTP"
        source="components/ui/input-otp.tsx"
        description="Use an OTP input for a one-time code, such as a sign-in code from an email."
      >
        <Example label="Six digits">
          <InputOTP maxLength={6} aria-label="Sign-in code">
            <InputOTPGroup>
              <InputOTPSlot index={0} />
              <InputOTPSlot index={1} />
              <InputOTPSlot index={2} />
            </InputOTPGroup>
            <InputOTPSeparator />
            <InputOTPGroup>
              <InputOTPSlot index={3} />
              <InputOTPSlot index={4} />
              <InputOTPSlot index={5} />
            </InputOTPGroup>
          </InputOTP>
        </Example>
        <Example label="Disabled">
          <InputOTP maxLength={4} aria-label="PIN" disabled defaultValue="4821">
            <InputOTPGroup>
              <InputOTPSlot index={0} />
              <InputOTPSlot index={1} />
              <InputOTPSlot index={2} />
              <InputOTPSlot index={3} />
            </InputOTPGroup>
          </InputOTP>
        </Example>
      </Showcase>
    </>
  );
}
