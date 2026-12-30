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

  /** Finite number (float64). Same as `v.float()`. */
  number: (): Validator<number, false> => validator("number"),

  /**
   * 64-bit float. Alias for `v.number()` so the validator API matches the
   * schema DSL (which uses `field.float()`). Prefer this in new code.
   */
  float: (): Validator<number, false> => validator("number"),

  /** Whole number. A value with a fraction is refused. */
  int: (): Validator<number, false> => validator("int"),

  /** Boolean. Same as `v.bool()`. */
  boolean: (): Validator<boolean, false> => validator("boolean"),

  /**
   * Boolean. Alias for `v.boolean()` so the validator API matches the
   * schema DSL (which uses `field.bool()`). Prefer this in new code.
   */
  bool: (): Validator<boolean, false> => validator("boolean"),

  /**
   * ISO-8601 date or date and time, with or without a time zone:
   * `2026-05-01`, `2026-05-01T09:30`, `2026-05-01T09:30:00.000Z`. The value
   * must be a real date. The handler gets the string as it was sent; the
   * stored column type comes from the schema (`field.datetime()`).
   */
  datetime: (): Validator<string, false> => validator("datetime"),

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

  /** Optional value (may be omitted). */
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
// ---------------------------------------------------------------------------

/**
 * Check `args` against `schema`. When valid, `args` in the result holds only
 * the declared fields, at every level, and `undeclared` names the fields it
 * left out. A handler can pass its whole args object to `ctx.db.insert`, so a
 * caller must not be able to add columns to it. `v.any()` and `v.json()`
 * values are kept whole.
 */
export function validateArgs(
  args: unknown,
  schema: Record<string, Validator>
): {
  valid: boolean;
  errors: string[];
  args: Record<string, unknown>;
  undeclared: string[];
} {
  const errors: string[] = [];
  const undeclared: string[] = [];

  if (typeof args !== "object" || args === null) {
    return { valid: false, errors: ["args must be an object"], args: {}, undeclared };
  }

  const obj = args as Record<string, unknown>;

  for (const [key, validator] of Object.entries(schema)) {
    const value = Object.hasOwn(obj, key) ? obj[key] : undefined;

    if (value === undefined || value === null) {
      if (!validator.optional) {
        errors.push(`Missing required field "${key}" (type: ${validator.type})`);
      }
      continue;
    }

    const err = validateValue(value, validator, key);
    if (err) errors.push(err);
  }

  if (errors.length > 0) return { valid: false, errors, args: {}, undeclared };
  return { valid: true, errors, args: declaredFields(obj, schema, "", undeclared), undeclared };
}

/** The fields of `value` that `fields` declares. */
function declaredFields(
  value: Record<string, unknown>,
  fields: Record<string, Validator>,
  path: string,
  undeclared: string[]
): Record<string, unknown> {
  const kept: Record<string, unknown> = {};
  for (const key of Object.keys(value)) {
    const at = path ? `${path}.${key}` : key;
    if (Object.hasOwn(fields, key)) {
      kept[key] = declaredValue(value[key], fields[key]!, at, undeclared);
    } else {
      undeclared.push(at);
    }
  }
  return kept;
}

/** `value`, which passed `validator`, without undeclared object fields. */
function declaredValue(
  value: unknown,
  validator: Validator,
  path: string,
  undeclared: string[]
): unknown {
  if (value === undefined || value === null) return value;
  switch (validator.type) {
    case "array": {
      const items = validator.items;
      if (!items || !Array.isArray(value)) return value;
      return value.map((item, i) => declaredValue(item, items, `${path}[${i}]`, undeclared));
    }
    case "object":
      if (!validator.fields) return value;
      return declaredFields(value as Record<string, unknown>, validator.fields, path, undeclared);
    case "union": {
      // The matching variant that keeps the most of the value.
      let best: { value: unknown; undeclared: string[] } | null = null;
      for (const variant of validator.variants ?? []) {
        if (validateValue(value, variant, path) !== null) continue;
        const left: string[] = [];
        const kept = declaredValue(value, variant, path, left);
        if (!best || left.length < best.undeclared.length) best = { value: kept, undeclared: left };
        if (left.length === 0) break;
      }
      if (!best) return value;
      undeclared.push(...best.undeclared);
      return best.value;
    }
    default:
      return value;
  }
}

const ISO_DATE_TIME =
  /^(\d{4})-(\d{2})-(\d{2})(?:[Tt ](\d{2}):(\d{2})(?::(\d{2})(?:[.,]\d+)?)?(?:[Zz]|[+-](\d{2}):?(\d{2}))?)?$/;

/** True for an ISO-8601 date, or date and time, that exists. */
function isIsoDateTime(value: string): boolean {
  const m = ISO_DATE_TIME.exec(value);
  if (!m) return false;
  const [year, month, day, hour, minute, second, zoneHour, zoneMinute] = m
    .slice(1)
    .map((part) => Number(part ?? 0)) as [number, number, number, number, number, number, number, number];
  if (month < 1 || month > 12) return false;
  const leap = (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1]!;
  return (
    day >= 1 &&
    day <= days &&
    hour <= 23 &&
    minute <= 59 &&
    second <= 59 &&
    zoneHour <= 23 &&
    zoneMinute <= 59
  );
}

function validateValue(
  value: unknown,
  validator: Validator,
  path: string
): string | null {
  switch (validator.type) {
    case "string":
      return typeof value === "string"
        ? null
        : `${path}: expected string, got ${typeof value}`;
    case "number":
      if (typeof value !== "number") return `${path}: expected number, got ${typeof value}`;
      return Number.isFinite(value) ? null : `${path}: expected a finite number, got ${value}`;
    case "int":
      if (typeof value !== "number") return `${path}: expected whole number, got ${typeof value}`;
      return Number.isInteger(value) ? null : `${path}: expected whole number, got ${value}`;
    case "datetime":
      if (typeof value !== "string") return `${path}: expected datetime string, got ${typeof value}`;
      return isIsoDateTime(value)
        ? null
        : `${path}: expected an ISO 8601 date or datetime, such as 2026-05-01T09:30:00Z`;
    case "boolean":
      return typeof value === "boolean"
        ? null
        : `${path}: expected boolean, got ${typeof value}`;
    case "id":
      return typeof value === "string"
        ? null
        : `${path}: expected id string, got ${typeof value}`;
    case "null":
      return value === null
        ? null
        : `${path}: expected null, got ${typeof value}`;
    case "any":
      return null;
    case "json":
      // Any JSON shape is legal, including null — presence/absence is
      // handled by the optional pass above.
      return null;
    case "literal":
      return value === validator.value
        ? null
        : `${path}: expected literal ${JSON.stringify(validator.value)}, got ${JSON.stringify(value)}`;
    case "array":
      if (!Array.isArray(value))
        return `${path}: expected array, got ${typeof value}`;
      if (validator.items) {
        for (let i = 0; i < value.length; i++) {
          const err = validateValue(value[i], validator.items, `${path}[${i}]`);
          if (err) return err;
        }
      }
      return null;
    case "object":
      if (typeof value !== "object" || value === null || Array.isArray(value))
        return `${path}: expected object`;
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
