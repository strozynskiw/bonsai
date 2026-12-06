// Stable URLs (SPEC §3) and keyboard stepping (SPEC §4.5).
//
// Single-workspace server: a session lives at `/s/<id>` and its review at
// `/s/<id>/review`. A hub will prefix these with `/p/<project>`.

const SESSION_PATH = /^\/s\/([1-9][0-9]{0,15})(\/review)?$/;

/**
 * @param {string} pathname
 * @returns {{ session: number|null, review: boolean }}
 */
export function parseRoute(pathname) {
  const match = SESSION_PATH.exec(pathname);
  if (!match) return { session: null, review: false };
  return { session: Number(match[1]), review: !!match[2] };
}

/** @param {{ session: number|null, review: boolean }} route */
export function routePath(route) {
  if (route.session == null) return '/';
  return `/s/${route.session}${route.review ? '/review' : ''}`;
}

/**
 * The id `delta` rows away from `current` in sidebar order, clamped to the
 * ends. With nothing selected, `j` starts at the top and `k` at the bottom.
 * @param {number[]} ids
 * @param {number|null|undefined} current
 * @param {1|-1} delta
 * @returns {number|null}
 */
export function stepSession(ids, current, delta) {
  if (!ids.length) return null;
  const index = current == null ? -1 : ids.indexOf(current);
  if (index < 0) return delta > 0 ? ids[0] : ids[ids.length - 1];
  return ids[Math.min(ids.length - 1, Math.max(0, index + delta))];
}

/**
 * The next pending card to focus, wrapping around. `current` is -1 when no
 * card holds focus: `]` then starts at the first card and `[` at the last.
 * @param {number} count
 * @param {number} current
 * @param {1|-1} delta
 * @returns {number} -1 when there are no cards
 */
export function stepPrompt(count, current, delta) {
  if (count <= 0) return -1;
  if (current < 0) return delta > 0 ? 0 : count - 1;
  return (current + delta + count) % count;
}

/**
 * Plain single-key shortcuts must not fire while the user types or a dialog
 * is open, and never with a modifier held.
 * @param {KeyboardEvent} e
 */
export function isPlainKey(e) {
  if (e.metaKey || e.ctrlKey || e.altKey) return false;
  const target = /** @type {Element|null} */ (e.target);
  if (target?.closest?.('input, textarea, select, [contenteditable=""], [contenteditable="true"], dialog[open]')) return false;
  return true;
}
