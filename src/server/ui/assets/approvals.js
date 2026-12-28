// Requests of the open chat, answered one at a time above the message box.
import { el } from './dom.js';
import { entryKey } from './responses.js';
import { answeredLine, promptBrief, renderPending } from './view.js';

/** A click that lands just after the card changed was aimed at the old one. */
export const SETTLE_MS = 400;

/**
 * Every waiting request keeps its own live card, so a half-finished answer
 * survives moving between them; only one card shows. Answered rows stay in
 * the list until nothing waits, which keeps the buttons where they are.
 */
export class ApprovalDeck {
  /** `leave` gets the focus when the last focused request is gone. */
  constructor({ box, cards, list, leave = () => {}, now = () => Date.now() }) {
    Object.assign(this, { box, cards, list, leave, now });
    /** Rows of this run: `{key, request, state}`; state is '' while waiting. */
    this.rows = [];
    this.current = null;
    this.changedAt = -Infinity;
    // Capture: no button inside the card may see an early click. Keyboard and
    // screen reader presses (detail 0) name their button, so they always count.
    box.addEventListener('click', event => {
      if (event.detail === 0 || this.now() - this.changedAt >= SETTLE_MS || list.contains(event.target)) return;
      event.preventDefault();
      event.stopPropagation();
    }, true);
    list.addEventListener('keydown', event => {
      const step = { ArrowDown: 1, ArrowUp: -1 }[event.key];
      if (!step) return;
      event.preventDefault();
      const buttons = [...list.querySelectorAll('button:not(:disabled)')];
      buttons[buttons.indexOf(document.activeElement) + step]?.focus();
    });
  }

  render(pending, onAnswer, sessionId, runId, responses) {
    const focused = this.cards.contains(document.activeElement);
    const keys = pending.map(request => entryKey(sessionId, request, runId));
    const owner = `${sessionId}:${runId}`;
    if (owner !== this.owner || !keys.length) this.rows = [];
    this.owner = owner;
    for (const row of this.rows) if (!row.state && !keys.includes(row.key)) row.state = 'Closed';
    pending.forEach((request, i) => {
      if (!this.rows.some(row => row.key === keys[i])) this.rows.push({ key: keys[i], request, state: '' });
    });
    renderPending(this.cards, pending, async (request, value, id, run) => {
      await onAnswer(request, value, id, run);
      const row = this.rows.find(entry => entry.key === entryKey(id, request, run));
      if (row) row.state = answeredLine(request, value).split(' · ')[0];
      this.draw();
    }, sessionId, runId, responses);
    this.draw(focused);
  }

  /** Brings the request of `card` to the front. */
  show(card) {
    if (!card || card.dataset.prompt === this.current) return;
    this.current = card.dataset.prompt;
    this.draw();
  }

  draw(focused = this.cards.contains(document.activeElement)) {
    const open = this.rows.filter(row => !row.state);
    if (!open.some(row => row.key === this.current)) {
      // Go on with the next one below, then start again from the top.
      const from = this.rows.findIndex(row => row.key === this.current);
      this.current = (open.find(row => this.rows.indexOf(row) > from) ?? open[0])?.key ?? null;
    }
    this.box.hidden = !open.length;
    for (const card of this.cards.children) {
      card.hidden = card.dataset.prompt !== this.current;
      const label = card.querySelector('.attention-label');
      if (label) label.textContent = open.length > 1 ? open.length + ' waiting' : 'Waiting for you';
    }
    const changed = this.displayed !== this.current;
    if (changed || this.rowCount !== this.rows.length) {
      // Never inherit a previous request's scroll offset. An update to the
      // queue alone must not interrupt someone reading a long command.
      if (changed) this.box.scrollTop = 0;
      this.displayed = this.current;
      this.rowCount = this.rows.length;
      this.changedAt = this.now();
      // Move on to the card itself, never to a decision inside it.
      if (focused) {
        const next = [...this.cards.children].find(card => !card.hidden);
        if (next) next.focus({ preventScroll: true });
        else this.leave();
      }
    }
    const key = JSON.stringify([this.current, this.rows.map(row => [row.key, row.state])]);
    if (key === this.listKey) return;
    this.listKey = key;
    const rowKey = this.list.contains(document.activeElement) ? document.activeElement.dataset.key : null;
    this.list.hidden = this.rows.length < 2;
    this.list.replaceChildren(...(this.rows.length < 2 ? [] : this.rows).map(row => {
      const brief = promptBrief(row.request);
      const line = el('button');
      const selected = row.key === this.current;
      line.dataset.key = row.key;
      line.disabled = !!row.state;
      line.setAttribute('aria-current', String(selected));
      const marker = el('span', 'marker', row.state ? '✓' : selected ? '>' : '');
      marker.setAttribute('aria-hidden', 'true');
      line.append(marker, el('span', 'what', brief.text),
        el('span', 'meta', row.state || brief.kind));
      line.title = brief.text;
      line.addEventListener('click', () => {
        this.show([...this.cards.children].find(card => card.dataset.prompt === row.key));
        this.list.querySelector('[aria-current="true"]')?.focus({ preventScroll: true });
      });
      const item = el('li');
      item.append(line);
      return item;
    }));
    if (rowKey) [...this.list.querySelectorAll('button')].find(line => line.dataset.key === rowKey)?.focus({ preventScroll: true });
  }
}
