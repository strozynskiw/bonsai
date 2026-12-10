import { decodeComponent } from './decode.ts';

export type QueryParams = Record<string, string | string[]>;

/** Parse a URL query string into an object. */
export function parseQueryString(input: string): QueryParams {
  const out: QueryParams = {};
  const body = input.startsWith('?') ? input.slice(1) : input;
  if (body === '') {
    return out;
  }
  for (const pair of body.split('&')) {
    const eq = pair.indexOf('=');
    const rawKey = eq === -1 ? pair : pair.slice(0, eq);
    const rawValue = eq === -1 ? '' : pair.slice(eq + 1);
    const key = decodeComponent(rawKey);
    const value = decodeComponent(rawValue);
    if (Object.prototype.hasOwnProperty.call(out, key)) {
      const existing = out[key];
      if (Array.isArray(existing)) {
        existing.push(value);
      } else {
        out[key] = [existing, value];
      }
    } else {
      out[key] = value;
    }
  }
  return out;
}
