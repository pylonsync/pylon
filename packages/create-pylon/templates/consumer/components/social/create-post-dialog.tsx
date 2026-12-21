"use client";

import { useEffect, useRef, useState } from "react";
import { ImagePlus } from "lucide-react";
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
import { Field, FieldDescription, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { cn } from "@/lib/utils";
import { CAPTION_MAX } from "@/lib/social";

const MAX_BYTES = 10 * 1024 * 1024;

export type PostShape = "square" | "portrait";

export interface NewPost {
  file: File;
  caption: string;
  shape: PostShape;
}

/**
 * Choose a photo, pick the crop, write a caption, share. `onShare` uploads
 * and stores the post; the dialog closes when it finishes.
 */
export function CreatePostDialog({
  open,
  onOpenChange,
  onShare,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onShare: (post: NewPost) => Promise<void>;
}) {
  const input = useRef<HTMLInputElement | null>(null);
  const [file, setFile] = useState<File | null>(null);
  const [preview, setPreview] = useState<string | null>(null);
  const [shape, setShape] = useState<PostShape>("square");
  const [caption, setCaption] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);

  useEffect(() => {
    if (!file) {
      setPreview(null);
      return;
    }
    const url = URL.createObjectURL(file);
    setPreview(url);
    return () => URL.revokeObjectURL(url);
  }, [file]);

  useEffect(() => {
    if (open) return;
    setFile(null);
    setCaption("");
    setShape("square");
    setError(null);
    setBusy(false);
  }, [open]);

  function choose(next: File | undefined | null) {
    if (!next) return;
    if (!next.type.startsWith("image/")) return setError("Choose a photo.");
    if (next.size > MAX_BYTES) return setError("Choose a photo smaller than 10 MB.");
    setError(null);
    setFile(next);
  }

  async function share() {
    if (!file) return;
    setBusy(true);
    setError(null);
    try {
      await onShare({ file, caption, shape });
      onOpenChange(false);
    } catch {
      // The dialog stays open with the photo. The caller shows the error.
      setBusy(false);
    }
  }

  return (
    <Dialog open={open} onOpenChange={(next) => (busy ? null : onOpenChange(next))}>
      <DialogContent className={cn(file ? "sm:max-w-3xl" : "sm:max-w-md")}>
        <DialogHeader>
          <DialogTitle>New post</DialogTitle>
          <DialogDescription>
            {file ? "Pick the crop and write a caption." : "Choose a photo of up to 10 MB."}
          </DialogDescription>
        </DialogHeader>

        <Input
          ref={input}
          type="file"
          accept="image/*"
          className="sr-only"
          tabIndex={-1}
          aria-hidden="true"
          onChange={(event) => choose(event.target.files?.[0])}
        />

        {!file ? (
          <div
            onDragOver={(event) => {
              event.preventDefault();
              setDragging(true);
            }}
            onDragLeave={() => setDragging(false)}
            onDrop={(event) => {
              event.preventDefault();
              setDragging(false);
              choose(event.dataTransfer.files?.[0]);
            }}
            className={cn(
              "flex aspect-[4/3] flex-col items-center justify-center gap-4 rounded-lg border border-dashed p-8",
              dragging && "bg-muted",
            )}
          >
            <ImagePlus className="size-12 text-muted-foreground" strokeWidth={1} />
            <p className="text-sm text-muted-foreground">Drag a photo here</p>
            <Button onClick={() => input.current?.click()}>Choose a photo</Button>
          </div>
        ) : (
          <div className="grid gap-4 md:grid-cols-[1fr_280px]">
            <div className="flex items-center justify-center overflow-hidden rounded-lg bg-muted">
              {preview ? (
                <img
                  src={preview}
                  alt="The photo to share"
                  className={cn(
                    "w-full object-cover",
                    // The width cap keeps the preview at most 50vh high and
                    // keeps the crop the same as the published photo.
                    shape === "portrait" ? "aspect-[4/5] max-w-[40vh]" : "aspect-square max-w-[50vh]",
                  )}
                />
              ) : null}
            </div>
            <div className="flex flex-col gap-4">
              <Field>
                <FieldLabel>Crop</FieldLabel>
                <ToggleGroup
                  variant="outline"
                  spacing={0}
                  value={[shape]}
                  deselectable={false}
                  aria-label="Crop"
                  onValueChange={(next: string[]) => {
                    if (next[0] === "square" || next[0] === "portrait") setShape(next[0]);
                  }}
                >
                  <ToggleGroupItem value="square" className="flex-1">Square</ToggleGroupItem>
                  <ToggleGroupItem value="portrait" className="flex-1">Portrait</ToggleGroupItem>
                </ToggleGroup>
              </Field>
              <Field>
                <FieldLabel htmlFor="caption">Caption</FieldLabel>
                <Textarea
                  id="caption"
                  value={caption}
                  maxLength={CAPTION_MAX}
                  rows={6}
                  placeholder="Write a caption. Use @username to mention someone."
                  className="resize-none"
                  onChange={(event) => setCaption(event.target.value)}
                />
                <FieldDescription className="text-right tabular-nums">
                  {caption.length.toLocaleString("en-US")}/{CAPTION_MAX.toLocaleString("en-US")}
                </FieldDescription>
              </Field>
            </div>
          </div>
        )}

        {error ? (
          <Alert variant="destructive">
            <AlertDescription>{error}</AlertDescription>
          </Alert>
        ) : null}

        {file ? (
          <DialogFooter>
            <Button variant="outline" disabled={busy} onClick={() => input.current?.click()}>
              Choose another photo
            </Button>
            <Button disabled={busy} onClick={share}>
              {busy ? "Sharing…" : "Share"}
            </Button>
          </DialogFooter>
        ) : null}
      </DialogContent>
    </Dialog>
  );
}
