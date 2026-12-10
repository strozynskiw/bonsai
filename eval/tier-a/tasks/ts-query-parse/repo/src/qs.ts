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
    const key = eq === -1 ? pair : pair.slice(0, eq);
    const value = eq === -1 ? '' : decodeComponent(pair.slice(eq + 1));
    out[key] = value;
  }
  return out;
}
