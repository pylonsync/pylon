/**
 * `field.string().unsearchable()` manifest contract:
 *   - the flag serializes as `unsearchable: true` (the Rust
 *     `ManifestField` reads that key), and only when set
 *   - it composes with the other modifiers in any order
 *   - it is refused on non-text fields
 */
import { expect, test } from "bun:test";
import { entitiesToManifest, field } from "./index";

test(".unsearchable() serializes as unsearchable on string and richtext fields", () => {
  const [ent] = entitiesToManifest([
    {
      name: "Envelope",
      fields: {
        body: field.string().unsearchable(),
        notes: field.richtext().optional().unsearchable().max(500),
        token: field.string().syncOmit().unsearchable(),
        subject: field.string(),
      },
    },
  ]);
  const byName = (n: string) => ent.fields.find((f) => f.name === n)!;
  expect(byName("body").unsearchable).toBe(true);
  expect(byName("notes").unsearchable).toBe(true);
  expect(byName("notes").optional).toBe(true);
  expect(byName("notes").maxLength).toBe(500);
  expect(byName("token").unsearchable).toBe(true);
  expect(byName("token").syncOmit).toBe(true);
  // Not set, no key: unannotated manifests are unchanged.
  expect("unsearchable" in byName("subject")).toBe(false);
});

test(".unsearchable() is refused on other field types", () => {
  expect(() => field.int().unsearchable()).toThrow(/field.string/);
  expect(() => field.json().unsearchable()).toThrow(/field.string/);
  expect(() => field.bool().unsearchable()).toThrow(/field.string/);
  expect(() => field.enum(["a", "b"]).unsearchable()).not.toThrow();
});
