export function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * Merge `override` onto `base` and return a new object.
 */
export function deepMerge<T extends Record<string, unknown>>(base: T, override: T): T {
  const out: Record<string, unknown> = { ...base };
  for (const key of Object.keys(override)) {
    const current = out[key];
    const incoming = override[key];
    if (isPlainObject(current) && isPlainObject(incoming)) {
      out[key] = deepMerge(current, incoming);
    } else {
      out[key] = incoming;
    }
  }
  return out as T;
}
