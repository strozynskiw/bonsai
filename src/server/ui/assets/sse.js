// Minimal text/event-stream parser over a fetch body.

/**
 * Yields `{event, id, data}` for every dispatched server-sent event.
 *
 * Lines are scanned with a moving index: the buffer is cut once per network
 * chunk, never once per line, so a chunk carrying thousands of small events
 * (a token burst) or one megabyte snapshot line costs linear time.
 * @param {ReadableStream<Uint8Array>} body
 */
export async function* readEvents(body) {
  const reader = body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = '';
  let event = blank();
  // Buffer prefix already known to hold no line ending (a long line that
  // arrives over many reads is scanned once, not once per read).
  let scanned = 0;
  try {
    for (;;) {
      const { value, done } = await reader.read();
      // At the end, a trailing \r is a line ending on its own.
      if (done && !buffer.endsWith('\r')) return;
      if (!done) buffer += value;
      let start = 0;
      // Next \n and \r at or after `start`; each is searched for again only
      // once it falls behind, so a buffer without \r is scanned once.
      let nextN = -2;
      let nextR = -2;
      for (;;) {
        const from = Math.max(start, scanned);
        if (nextN !== -1 && nextN < start) nextN = buffer.indexOf('\n', from);
        if (nextR !== -1 && nextR < start) nextR = buffer.indexOf('\r', from);
        const end = nextR < 0 ? nextN : nextN < 0 ? nextR : Math.min(nextN, nextR);
        if (end < 0) break;
        // A lone \r at the end of the buffer may be the first half of \r\n.
        if (!done && buffer.charCodeAt(end) === 13 && end + 1 === buffer.length) break;
        const line = buffer.slice(start, end);
        start = end + (buffer.charCodeAt(end) === 13 && buffer.charCodeAt(end + 1) === 10 ? 2 : 1);
        if (line === '') {
          if (event.data.length) {
            yield { event: event.event, id: event.id, data: event.data.join('\n') };
          }
          event = blank();
          continue;
        }
        if (line.charCodeAt(0) === 58) continue; // ':' comment
        const colon = line.indexOf(':');
        const field = colon < 0 ? line : line.slice(0, colon);
        let value = colon < 0 ? '' : line.slice(colon + 1);
        if (value.charCodeAt(0) === 32) value = value.slice(1);
        if (field === 'event') event.event = value;
        else if (field === 'data') event.data.push(value);
        else if (field === 'id') event.id = value;
      }
      if (done) return;
      if (start > 0) buffer = buffer.slice(start);
      // Everything left but a possible trailing \r has been searched.
      scanned = Math.max(0, buffer.length - 1);
    }
  } finally {
    // On resync, cancel the private decoder so its pipe releases the fetch
    // body. Releasing just the reader lock leaves the old stream open.
    await reader.cancel().catch(() => {});
  }
}

function blank() {
  return { event: 'message', id: /** @type {string|null} */ (null), data: /** @type {string[]} */ ([]) };
}
