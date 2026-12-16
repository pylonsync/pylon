"use client";

import { Checkbox } from "@/components/ui/checkbox";
import {
  Combobox,
  ComboboxChip,
  ComboboxChips,
  ComboboxChipsInput,
  ComboboxContent,
  ComboboxEmpty,
  ComboboxInput,
  ComboboxItem,
  ComboboxList,
  ComboboxValue,
  useComboboxAnchor,
} from "@/components/ui/combobox";
import { Field, FieldDescription, FieldLabel } from "@/components/ui/field";
import { Label } from "@/components/ui/label";
import {
  NativeSelect,
  NativeSelectOptGroup,
  NativeSelectOption,
} from "@/components/ui/native-select";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import {
  Select,
  SelectContent,
  SelectGroup,
  SelectItem,
  SelectLabel,
  SelectSeparator,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Slider } from "@/components/ui/slider";
import { Switch } from "@/components/ui/switch";
import { Example, Showcase } from "../showcase";
import { CalendarShowcase } from "./calendar-showcase";

const CUSTOMERS = [
  "Acme Corporation",
  "Bluebird Logistics",
  "Contoso Health",
  "Northwind Traders",
  "Fabrikam Studio",
  "Tailspin Air",
];

const TAGS = ["Enterprise", "Renewal", "Upsell", "At risk", "Partner"];

/** Controls that pick a value from a set. */
export function ChoiceShowcases() {
  return (
    <>
      <Showcase
        id="select"
        title="Select"
        source="components/ui/select.tsx"
        description="Use a select to pick one value from a list in a form."
      >
        <Example label="With a placeholder">
          <div className="flex flex-col gap-2">
            <Label htmlFor="showcase-plan">Plan</Label>
            <Select>
              <SelectTrigger id="showcase-plan" className="w-48">
                <SelectValue placeholder="Select a plan" />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="free">Free</SelectItem>
                <SelectItem value="pro">Pro</SelectItem>
                <SelectItem value="team">Team</SelectItem>
                <SelectItem value="enterprise" disabled>
                  Enterprise
                </SelectItem>
              </SelectContent>
            </Select>
          </div>
        </Example>
        <Example label="Groups and a default value">
          <Select defaultValue="usd">
            <SelectTrigger aria-label="Currency" className="w-48">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectGroup>
                <SelectLabel>Americas</SelectLabel>
                <SelectItem value="usd">US dollar</SelectItem>
                <SelectItem value="cad">Canadian dollar</SelectItem>
              </SelectGroup>
              <SelectSeparator />
              <SelectGroup>
                <SelectLabel>Europe</SelectLabel>
                <SelectItem value="eur">Euro</SelectItem>
                <SelectItem value="gbp">Pound sterling</SelectItem>
              </SelectGroup>
            </SelectContent>
          </Select>
        </Example>
        <Example label="Small and disabled">
          <Select defaultValue="open">
            <SelectTrigger size="sm" aria-label="Status" className="w-36">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="open">Open</SelectItem>
              <SelectItem value="closed">Closed</SelectItem>
            </SelectContent>
          </Select>
          <Select defaultValue="open" disabled>
            <SelectTrigger aria-label="Status, disabled" className="w-36">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="open">Open</SelectItem>
            </SelectContent>
          </Select>
        </Example>
      </Showcase>

      <Showcase
        id="native-select"
        title="Native select"
        source="components/ui/native-select.tsx"
        description="Use a native select when the browser picker is better, such as on a phone."
      >
        <Example label="Default">
          <NativeSelect aria-label="Country" defaultValue="us">
            <NativeSelectOption value="us">United States</NativeSelectOption>
            <NativeSelectOption value="ca">Canada</NativeSelectOption>
            <NativeSelectOption value="mx">Mexico</NativeSelectOption>
          </NativeSelect>
        </Example>
        <Example label="Groups, small and disabled">
          <NativeSelect aria-label="Time zone" size="sm" defaultValue="central">
            <NativeSelectOptGroup label="United States">
              <NativeSelectOption value="eastern">Eastern</NativeSelectOption>
              <NativeSelectOption value="central">Central</NativeSelectOption>
              <NativeSelectOption value="pacific">Pacific</NativeSelectOption>
            </NativeSelectOptGroup>
          </NativeSelect>
          <NativeSelect aria-label="Region" disabled>
            <NativeSelectOption>North America</NativeSelectOption>
          </NativeSelect>
        </Example>
      </Showcase>

      <Showcase
        id="combobox"
        title="Combobox"
        source="components/ui/combobox.tsx"
        description="Use a combobox to search a long list and pick a value."
      >
        <Example label="One value">
          <Combobox items={CUSTOMERS}>
            <ComboboxInput placeholder="Find a customer" aria-label="Customer" showClear />
            <ComboboxContent>
              <ComboboxEmpty>No customer matches.</ComboboxEmpty>
              <ComboboxList>
                {(item: string) => (
                  <ComboboxItem key={item} value={item}>
                    {item}
                  </ComboboxItem>
                )}
              </ComboboxList>
            </ComboboxContent>
          </Combobox>
        </Example>
        <Example label="More than one value">
          <TagCombobox />
        </Example>
        <Example label="Disabled">
          <Combobox items={CUSTOMERS} defaultValue="Acme Corporation">
            <ComboboxInput aria-label="Customer, disabled" disabled />
          </Combobox>
        </Example>
      </Showcase>

      <Showcase
        id="checkbox"
        title="Checkbox"
        source="components/ui/checkbox.tsx"
        description="Use a checkbox to turn on an option, or to pick more than one item."
      >
        <Example label="States">
          <Field orientation="horizontal" className="w-auto">
            <Checkbox id="showcase-terms" />
            <FieldLabel htmlFor="showcase-terms">Accept the terms</FieldLabel>
          </Field>
          <Field orientation="horizontal" className="w-auto">
            <Checkbox id="showcase-notify" defaultChecked />
            <FieldLabel htmlFor="showcase-notify">Notify the owner</FieldLabel>
          </Field>
          <Field orientation="horizontal" className="w-auto" data-disabled>
            <Checkbox id="showcase-locked" disabled defaultChecked />
            <FieldLabel htmlFor="showcase-locked">Locked</FieldLabel>
          </Field>
          <Field orientation="horizontal" className="w-auto" data-invalid>
            <Checkbox id="showcase-consent" aria-invalid />
            <FieldLabel htmlFor="showcase-consent">Consent is required</FieldLabel>
          </Field>
        </Example>
      </Showcase>

      <Showcase
        id="radio-group"
        title="Radio group"
        source="components/ui/radio-group.tsx"
        description="Use a radio group to pick one of two to five options that all show at once."
      >
        <RadioGroup defaultValue="monthly" aria-label="Billing period" className="max-w-sm">
          <Field orientation="horizontal">
            <RadioGroupItem value="monthly" id="showcase-monthly" />
            <FieldLabel htmlFor="showcase-monthly">Monthly</FieldLabel>
          </Field>
          <Field orientation="horizontal">
            <RadioGroupItem value="yearly" id="showcase-yearly" />
            <FieldLabel htmlFor="showcase-yearly">Yearly, two months free</FieldLabel>
          </Field>
          <Field orientation="horizontal" data-disabled>
            <RadioGroupItem value="custom" id="showcase-custom" disabled />
            <FieldLabel htmlFor="showcase-custom">Custom contract</FieldLabel>
          </Field>
        </RadioGroup>
      </Showcase>

      <Showcase
        id="switch"
        title="Switch"
        source="components/ui/switch.tsx"
        description="Use a switch for a setting that applies at once, with no save button."
      >
        <Example label="Sizes and states">
          <Field orientation="horizontal" className="w-auto">
            <Switch id="showcase-alerts" defaultChecked />
            <FieldLabel htmlFor="showcase-alerts">Email alerts</FieldLabel>
          </Field>
          <Field orientation="horizontal" className="w-auto">
            <Switch id="showcase-digest" size="sm" />
            <FieldLabel htmlFor="showcase-digest">Weekly digest</FieldLabel>
          </Field>
          <Field orientation="horizontal" className="w-auto" data-disabled>
            <Switch id="showcase-sso" disabled />
            <FieldLabel htmlFor="showcase-sso">Single sign-on</FieldLabel>
          </Field>
        </Example>
      </Showcase>

      <Showcase
        id="slider"
        title="Slider"
        source="components/ui/slider.tsx"
        description="Use a slider to set a number in a range when the exact number is not important."
      >
        <Example label="One value">
          <Field className="max-w-sm">
            <FieldLabel>Discount</FieldLabel>
            <Slider defaultValue={[15]} max={50} step={5} aria-label="Discount" />
            <FieldDescription>From 0 to 50 percent.</FieldDescription>
          </Field>
        </Example>
        <Example label="Range">
          <Slider defaultValue={[20, 80]} aria-label="Deal size" className="max-w-sm" />
        </Example>
        <Example label="Disabled">
          <Slider defaultValue={[40]} disabled aria-label="Volume" className="max-w-sm" />
        </Example>
      </Showcase>

      <CalendarShowcase />
    </>
  );
}

function TagCombobox() {
  const anchor = useComboboxAnchor();
  return (
    <Combobox items={TAGS} multiple defaultValue={["Enterprise", "Renewal"]}>
      <ComboboxChips ref={anchor} className="w-full max-w-sm">
        <ComboboxValue>
          {(values: string[]) =>
            values.map((value) => <ComboboxChip key={value} value={value}>{value}</ComboboxChip>)
          }
        </ComboboxValue>
        <ComboboxChipsInput placeholder="Add a tag" aria-label="Tags" />
      </ComboboxChips>
      <ComboboxContent anchor={anchor}>
        <ComboboxEmpty>No tag matches.</ComboboxEmpty>
        <ComboboxList>
          {(item: string) => (
            <ComboboxItem key={item} value={item}>
              {item}
            </ComboboxItem>
          )}
        </ComboboxList>
      </ComboboxContent>
    </Combobox>
  );
}
