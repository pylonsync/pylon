import type { ChangeEvent } from "react";
import { ImagePlus } from "lucide-react";
import { Field, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { isPhotoUrl } from "@/lib/catalog";

/** The listing photo: an upload area and a field for a photo link. */
export function PhotoField({
  imageUrl,
  uploaded,
  uploading,
  onFile,
  onUrlChange,
}: {
  /** An uploaded photo's same-origin path, or a pasted link. */
  imageUrl: string;
  /** True when `imageUrl` came from an upload. The link field is then empty. */
  uploaded: boolean;
  uploading: boolean;
  onFile: (file: File) => void;
  onUrlChange: (url: string) => void;
}) {
  function select(event: ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (file) onFile(file);
  }

  return (
    <Field>
      <FieldLabel htmlFor="listing-photo">Photo</FieldLabel>
      <label
        htmlFor="listing-photo"
        className="group flex min-h-40 cursor-pointer flex-col items-center justify-center gap-2 rounded-2xl border border-dashed border-input bg-card px-5 py-6 text-center transition-colors focus-within:ring-2 focus-within:ring-ring hover:bg-accent"
      >
        {isPhotoUrl(imageUrl) && !uploading ? (
          // eslint-disable-next-line @next/next/no-img-element
          <img src={imageUrl} alt="Listing photo" className="h-[120px] w-24 rounded-lg object-cover shadow-[var(--shadow-float)]" />
        ) : (
          <span className="grid size-11 place-items-center rounded-full bg-muted transition-transform duration-300 group-hover:scale-105">
            {uploading ? <Spinner /> : <ImagePlus aria-hidden="true" strokeWidth={1.5} className="size-5" />}
          </span>
        )}
        <span className="text-sm font-medium">
          {uploading ? "Uploading the photo" : imageUrl ? "Replace the photo" : "Upload a photo"}
        </span>
        <span className="text-xs text-muted-foreground">
          JPG, PNG, or WebP, 8 MB or smaller. Use natural light and a plain background.
        </span>
        <Input
          id="listing-photo"
          type="file"
          accept="image/jpeg,image/png,image/webp"
          onChange={select}
          disabled={uploading}
          className="sr-only"
        />
      </label>
      <FieldLabel htmlFor="imageUrl" className="sr-only">
        Photo link
      </FieldLabel>
      <Input
        id="imageUrl"
        type="text"
        inputMode="url"
        autoComplete="off"
        spellCheck={false}
        value={uploaded ? "" : imageUrl}
        onChange={(event) => onUrlChange(event.target.value)}
        placeholder="Or paste a photo link: https://…"
        className="h-10"
      />
    </Field>
  );
}
