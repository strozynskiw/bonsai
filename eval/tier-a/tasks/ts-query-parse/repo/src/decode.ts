/** Decode a single query-string component ('+' means space). */
export function decodeComponent(value: string): string {
  return value.replace(/\+/g, ' ');
}
