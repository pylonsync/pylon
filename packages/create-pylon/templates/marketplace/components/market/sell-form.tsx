"use client";

import { useState, type FormEvent } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Field, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput, InputGroupText } from "@/components/ui/input-group";
import { Spinner } from "@/components/ui/spinner";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { conditionLabel, type Listing } from "@/client/market";
import { CATEGORIES, CONDITIONS, draftProblem, isPhotoUrl, parsePrice, type ListingDraft } from "@/lib/catalog";
import { ListingCard } from "./listing-card";
import { PhotoField } from "./photo-field";

const EMPTY: ListingDraft = {
  title: "",
  description: "",
  imageUrl: "",
  price: "",
  category: CATEGORIES[0]!.id,
  condition: "good",
  location: "",
};

/**
 * The new-listing form with a preview of the grid card. `onUpload` returns
 * the uploaded photo's URL. `onSubmit` posts the listing and returns an error
 * message, or null when the page moves on.
 */
export function SellForm({
  sellerName,
  onUpload,
  onSubmit,
}: {
  sellerName: string;
  onUpload: (file: File) => Promise<string>;
  onSubmit: (draft: ListingDraft) => Promise<string | null>;
}) {
  const [draft, setDraft] = useState<ListingDraft>(EMPTY);
  const [uploading, setUploading] = useState(false);
  const [uploaded, setUploaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const set = (patch: Partial<ListingDraft>) => {
    setDraft((d) => ({ ...d, ...patch }));
    setErr(null);
  };

  async function upload(file: File) {
    if (!file.type.startsWith("image/")) return setErr("Choose an image file.");
    if (file.size > 8 * 1024 * 1024) return setErr("Choose an image of 8 MB or smaller.");
    setUploading(true);
    setErr(null);
    try {
      set({ imageUrl: await onUpload(file) });
      setUploaded(true);
    } catch (e) {
      setErr((e as Error).message ?? "The photo did not upload.");
    } finally {
      setUploading(false);
    }
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    const problem = draftProblem(draft);
    if (problem) return setErr(problem);
    setBusy(true);
    setErr(null);
    const result = await onSubmit(draft);
    if (result) {
      setErr(result);
      setBusy(false);
    }
  }

  const preview: Listing = {
    id: "preview",
    sellerId: "",
    sellerName,
    location: draft.location.trim() || undefined,
    title: draft.title.trim() || "Your item title",
    slug: "",
    description: draft.description,
    price: parsePrice(draft.price) ?? 0,
    category: draft.category,
    condition: draft.condition,
    status: "active",
    imageUrl: isPhotoUrl(draft.imageUrl) ? draft.imageUrl : undefined,
    seed: "preview",
    createdAt: new Date().toISOString(),
  };

  return (
    <div className="grid gap-8 lg:grid-cols-[minmax(0,1fr)_220px]">
      {/* submit() checks every field with draftProblem. */}
      <form onSubmit={submit} className="flex min-w-0 flex-col gap-6">
        <PhotoField
          imageUrl={draft.imageUrl}
          uploaded={uploaded}
          uploading={uploading}
          onFile={(file) => void upload(file)}
          onUrlChange={(imageUrl) => {
            setUploaded(false);
            set({ imageUrl });
          }}
        />
        <Field>
          <FieldLabel htmlFor="title">Title</FieldLabel>
          <Input
            id="title"
            autoComplete="off"
            maxLength={80}
            value={draft.title}
            onChange={(e) => set({ title: e.target.value })}
            placeholder="Walnut desk lamp, 1970s"
            className="h-10"
          />
        </Field>
        <FieldSet>
          <FieldLegend variant="label">Category</FieldLegend>
          <ToggleGroup
            aria-label="Category"
            variant="outline"
            size="sm"
            deselectable={false}
            value={[draft.category]}
            onValueChange={(next) => next[0] && set({ category: next[0] })}
            className="flex-wrap"
          >
            {CATEGORIES.map((c) => (
              <ToggleGroupItem key={c.id} value={c.id} className="rounded-full px-3 aria-pressed:bg-foreground aria-pressed:text-background">
                {c.label}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
        </FieldSet>
        <FieldSet>
          <FieldLegend variant="label">Condition</FieldLegend>
          <ToggleGroup
            aria-label="Condition"
            variant="outline"
            deselectable={false}
            value={[draft.condition]}
            onValueChange={(next) => next[0] && set({ condition: next[0] })}
            className="grid w-full grid-cols-4"
          >
            {CONDITIONS.map((c) => (
              <ToggleGroupItem key={c} value={c} className="aria-pressed:bg-foreground aria-pressed:text-background">
                {conditionLabel(c)}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
        </FieldSet>
        <FieldGroup className="grid gap-5 sm:grid-cols-2">
          <Field>
            <FieldLabel htmlFor="price">Price</FieldLabel>
            <InputGroup className="h-10">
              <InputGroupAddon>
                <InputGroupText>$</InputGroupText>
              </InputGroupAddon>
              <InputGroupInput
                id="price"
                inputMode="decimal"
                autoComplete="off"
                value={draft.price}
                onChange={(e) => set({ price: e.target.value })}
                placeholder="0"
                className="tabular-nums"
              />
            </InputGroup>
          </Field>
          <Field>
            <FieldLabel htmlFor="location">Location</FieldLabel>
            <Input
              id="location"
              autoComplete="address-level2"
              value={draft.location}
              onChange={(e) => set({ location: e.target.value })}
              placeholder="Denver, CO"
              className="h-10"
            />
          </Field>
        </FieldGroup>
        <Field>
          <FieldLabel htmlFor="description">Description</FieldLabel>
          <Textarea
            id="description"
            rows={4}
            value={draft.description}
            onChange={(e) => set({ description: e.target.value })}
            placeholder="Condition, measurements, what is included, pickup or shipping"
          />
        </Field>
        {err ? (
          <Alert variant="destructive">
            <AlertDescription>{err}</AlertDescription>
          </Alert>
        ) : null}
        <div className="flex flex-col gap-3 border-t pt-5 sm:flex-row sm:items-center sm:justify-between">
          <p className="text-sm text-muted-foreground">
            You post as <span className="font-medium text-foreground">{sellerName}</span>. Offers go to your dashboard.
          </p>
          <Button type="submit" disabled={busy || uploading} className="h-11 rounded-full px-6">
            {busy ? <Spinner /> : null}
            {busy ? "Posting" : "Post listing"}
          </Button>
        </div>
      </form>
      <aside className="hidden lg:block">
        <div className="sticky top-0">
          <h2 className="mb-3 text-sm font-medium text-muted-foreground">Preview in the grid</h2>
          <div className="pointer-events-none" inert>
            <ListingCard listing={preview} watch={false} sizes="220px" />
          </div>
        </div>
      </aside>
    </div>
  );
}
