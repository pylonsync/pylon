import type { ReactNode } from "react";
import { Field, FieldDescription, FieldLabel } from "@/components/ui/field";
import { InputGroup, InputGroupAddon } from "@/components/ui/input-group";

/** A labeled input with an icon at the start and an optional link beside the label. */
export function IconField({
  id,
  label,
  icon,
  trailing,
  description,
  children,
}: {
  id: string;
  label: string;
  icon: ReactNode;
  trailing?: ReactNode;
  description?: string;
  children: ReactNode;
}) {
  return (
    <Field>
      <div className="flex items-center justify-between gap-2">
        <FieldLabel htmlFor={id}>{label}</FieldLabel>
        {trailing}
      </div>
      <InputGroup className="h-9">
        <InputGroupAddon>{icon}</InputGroupAddon>
        {children}
      </InputGroup>
      {description ? <FieldDescription>{description}</FieldDescription> : null}
    </Field>
  );
}
