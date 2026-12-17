/**
 * Argument validators for function definitions.
 *
 * These serve double duty:
 * 1. Runtime validation — reject bad input before the handler runs.
 * 2. Type inference — TypeScript infers handler arg types from validators.
 *
 * @example
 * ```typescript
 * import { mutation, v } from "@pylonsync/functions";
 *
 * export default mutation({
 *   args: {
 *     name: v.string(),
 *     age: v.optional(v.number()),
 *     tags: v.array(v.string()),
 *   },
 *   async handler(ctx, args) {
 *     // args is typed as { name: string, age?: number, tags: string[] }
 *   },
 * });
 * ```
 */

import type {
  AnyValidator,
  InferArgs,
  InferValidator,
  Validator,
  ValidatorSchema,
} from "./types";

function validator<T>(
  type: string,
  extra?: Partial<Validator<T, false>>,
): Validator<T, false> {
  return { type, ...extra };
}

export const v = {
  /** String value. */
  string: (): Validator<string, false> => validator("string"),

  /** Number (float64). Same as `v.float()`. */
  number: (): Validator<number, false> => validator("number"),

  /**
   * 64-bit float. Alias for `v.number()` so the validator API matches the
   * schema DSL (which uses `field.float()`). Prefer this in new code.
   */
  float: (): Validator<number, false> => validator("number"),

  /** Integer. */
  int: (): Validator<number, false> => validator("int"),

  /** Boolean. Same as `v.bool()`. */
  boolean: (): Validator<boolean, false> => validator("boolean"),

  /**
   * Boolean. Alias for `v.boolean()` so the validator API matches the
   * schema DSL (which uses `field.bool()`). Prefer this in new code.
   */
  bool: (): Validator<boolean, false> => validator("boolean"),

  /**
   * ISO-8601 datetime string. Validates the shape of a string value; the
   * stored column type comes from the schema (`field.datetime()`).
   */
  datetime: (): Validator<string, false> => validator("string"),

  /**
   * Richtext string. Same runtime validation as `v.string()`; named
   * explicitly so server functions read as the matching schema type.
   */
  richtext: (): Validator<string, false> => validator("string"),

  /** ID reference to another entity. */
  id: (table: string): Validator<string, false> =>
    validator("id", { table }),

  /** Null value. */
  null: (): Validator<null, false> => validator("null"),

  /** Array of values. */
  array: <TValidator extends AnyValidator>(
    items: TValidator,
  ): Validator<InferValidator<TValidator>[], false> =>
    validator("array", { items }),

  /** Object with typed fields. */
  object: <TSchema extends ValidatorSchema>(
    fields: TSchema,
  ): Validator<InferArgs<TSchema>, false> =>
    validator("object", { fields }),

  /**
   * Optional value: the field may be omitted. It does not allow `null`.
   * To allow `null`, write `v.optional(v.union(v.string(), v.null()))`.
   */
  optional: <TValidator extends AnyValidator>(
    inner: TValidator,
  ): Validator<InferValidator<TValidator>, true> =>
    ({
      ...inner,
      optional: true,
    }) as Validator<InferValidator<TValidator>, true>,

  /** Union of multiple types. */
  union: <TVariants extends AnyValidator[]>(
    ...variants: TVariants
  ): Validator<InferValidator<TVariants[number]>, false> =>
    validator("union", { variants }),

  /** Exact literal value. */
  literal: <const TValue extends string | number | boolean>(
    value: TValue,
  ): Validator<TValue, false> => validator("literal", { value }),

  /** Any valid JSON value. */
  any: (): Validator<any, false> => validator("any"),

  /**
   * Arbitrary JSON value (object, array, or scalar). The validator-side
   * match for `field.json()` — accepts any JSON shape but types the arg
   * as `unknown`, so handlers narrow before use instead of getting `any`.
   */
  json: (): Validator<unknown, false> => validator("json"),
};

// ---------------------------------------------------------------------------
// Runtime validation
//
// One rule at every level: an omitted field is valid only when its
// validator is `v.optional(...)`. A `null` value is valid only when the
// validator accepts null: `v.null()`, `v.any()`, `v.json()`, or a union
// with one of those. `v.optional` does not make a field nullable.
// ---------------------------------------------------------------------------

export function validateArgs(
  args: unknown,
  schema: Record<string, Validator>
): { valid: boolean; errors: string[] } {
  const errors: string[] = [];

  if (typeof args !== "object" || args === null) {
    return { valid: false, errors: ["args must be an object"] };
  }

  const obj = args as Record<string, unknown>;

  for (const [key, validator] of Object.entries(schema)) {
    const value = obj[key];

    if (value === undefined) {
      if (!validator.optional) {
        errors.push(`Missing required field "${key}" (type: ${validator.type})`);
      }
      continue;
    }

    const err = validateValue(value, validator, key);
    if (err) errors.push(err);
  }

  return { valid: errors.length === 0, errors };
}

/** True when the validator accepts `null`. */
function acceptsNull(validator: Validator): boolean {
  switch (validator.type) {
    case "null":
    case "any":
    case "json":
      return true;
    case "union":
      return (validator.variants ?? []).some(acceptsNull);
    default:
      return false;
  }
}

/** The validator as code, for the hint in a null error. */
function validatorSource(validator: Validator): string {
  switch (validator.type) {
    case "id":
      return `v.id(${JSON.stringify(validator.table ?? "")})`;
    case "literal":
      return `v.literal(${JSON.stringify(validator.value)})`;
    case "array":
      return "v.array(...)";
    case "object":
      return "v.object({...})";
    default:
      return `v.${validator.type}()`;
  }
}

/** The kind of a value, for an error message: null and array by name. */
function kindOf(value: unknown): string {
  if (value === null) return "null";
  if (Array.isArray(value)) return "array";
  return typeof value;
}

function validateValue(
  value: unknown,
  validator: Validator,
  path: string
): string | null {
  if (value === null && !acceptsNull(validator)) {
    const hint =
      validator.type === "union"
        ? "add v.null() to the union to allow null"
        : `use v.union(${validatorSource(validator)}, v.null()) to allow null`;
    const expected = validator.type === "union" ? "one of the union's variants" : validator.type;
    return `${path}: expected ${expected}, got null (${hint})`;
  }
  switch (validator.type) {
    case "string":
      return typeof value === "string"
        ? null
        : `${path}: expected string, got ${kindOf(value)}`;
    case "number":
    case "int":
      return typeof value === "number"
        ? null
        : `${path}: expected number, got ${kindOf(value)}`;
    case "boolean":
      return typeof value === "boolean"
        ? null
        : `${path}: expected boolean, got ${kindOf(value)}`;
    case "id":
      return typeof value === "string"
        ? null
        : `${path}: expected id string, got ${kindOf(value)}`;
    case "null":
      return value === null
        ? null
        : `${path}: expected null, got ${kindOf(value)}`;
    case "any":
      return null;
    case "json":
      // Any JSON shape is legal, including null.
      return null;
    case "literal":
      return value === validator.value
        ? null
        : `${path}: expected literal ${JSON.stringify(validator.value)}, got ${JSON.stringify(value)}`;
    case "array":
      if (!Array.isArray(value))
        return `${path}: expected array, got ${kindOf(value)}`;
      if (validator.items) {
        for (let i = 0; i < value.length; i++) {
          const err = validateValue(value[i], validator.items, `${path}[${i}]`);
          if (err) return err;
        }
      }
      return null;
    case "object":
      if (typeof value !== "object" || value === null || Array.isArray(value))
        return `${path}: expected object, got ${kindOf(value)}`;
      if (validator.fields) {
        for (const [k, v] of Object.entries(validator.fields)) {
          const fieldVal = (value as Record<string, unknown>)[k];
          if (fieldVal === undefined && !v.optional) {
            return `${path}.${k}: required field missing`;
          }
          if (fieldVal !== undefined) {
            const err = validateValue(fieldVal, v, `${path}.${k}`);
            if (err) return err;
          }
        }
      }
      return null;
    case "union":
      if (validator.variants) {
        for (const variant of validator.variants) {
          if (validateValue(value, variant, path) === null) return null;
        }
        return `${path}: value does not match any variant`;
      }
      return null;
    default:
      return null;
  }
}
