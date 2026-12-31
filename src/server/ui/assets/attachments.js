// Authenticated images use short-lived object URLs; credentials never enter URLs.
import { el as element } from './dom.js';

export class TranscriptImages {
  #rows = new Map();
  #observer;
  #dialog;
  #original = null;
  #preview = null;
  constructor(api, root) {
    this.api = api;
    this.#observer = new IntersectionObserver(entries => {
      for (const entry of entries) {
        const row = this.#rows.get(entry.target);
        if (!row) continue;
        row.visible = entry.isIntersecting;
        if (row.visible) this.#load(row); else this.#release(row);
      }
    }, { root, rootMargin: '160px' });
  }

  mount(container, session, images) {
    if (!images?.length) return;
    const gallery = element('div', 'message-images');
    for (const image of images) {
      const button = element('button', 'message-image');
      button.setAttribute('aria-label', `Open image ${image.name}`);
      const thumb = element('img', 'image-thumbnail');
      thumb.alt = image.name;
      thumb.hidden = true;
      const status = element('span', 'image-load-status', 'Loading image…');
      button.append(thumb, status, element('span', 'image-name', image.name));
      const row = { button, thumb, status, session, image, visible: false, abort: null, url: null, error: false };
      button.addEventListener('click', () => row.error ? this.#load(row) : this.#open(row));
      this.#rows.set(button, row);
      this.#observer.observe(button);
      gallery.append(button);
    }
    container.append(gallery);
  }

  /** Run after transcript updates, including session switches and resyncs. */
  sweep() {
    for (const [button, row] of this.#rows) {
      if (button.isConnected) continue;
      this.#observer.unobserve(button);
      this.#release(row);
      this.#rows.delete(button);
    }
  }

  #release(row) {
    row.abort?.abort(); row.abort = null;
    if (row.url) URL.revokeObjectURL(row.url);
    row.url = null;
    row.thumb.removeAttribute('src'); row.thumb.hidden = true;
    row.status.hidden = false;
    row.status.textContent = 'Loading image…';
    row.error = false;
  }

  async #load(row) {
    if (row.abort || row.url || !row.visible) return;
    const abort = new AbortController(); row.abort = abort;
    row.error = false;
    row.status.textContent = 'Loading image…';
    try {
      const blob = await this.api().image(row.session, row.image.id, false, abort.signal);
      if (row.abort !== abort || !row.visible || !row.button.isConnected) return;
      row.url = URL.createObjectURL(blob);
      row.thumb.src = row.url; row.thumb.hidden = false;
      row.status.hidden = true;
    } catch (error) {
      if (abort.signal.aborted || row.abort !== abort) return;
      row.error = true;
      row.status.textContent = 'Image unavailable · Retry';
    } finally { if (row.abort === abort) row.abort = null; }
  }

  #closePreview() {
    this.#preview?.abort(); this.#preview = null;
    if (this.#original) URL.revokeObjectURL(this.#original);
    this.#original = null;
    this.#dialog?.querySelector('img')?.removeAttribute('src');
  }

  async #open(row) {
    if (!this.#dialog) {
      this.#dialog = element('dialog', 'image-dialog');
      const title = element('h2', '', 'Image'); title.id = 'image-preview-title';
      this.#dialog.setAttribute('aria-labelledby', title.id);
      const close = element('button', 'image-close', 'Close');
      close.addEventListener('click', () => this.#dialog.close());
      this.#dialog.addEventListener('close', () => this.#closePreview());
      const status = element('p', 'meta'); status.setAttribute('role', 'status');
      this.#dialog.append(title, close, status, element('img', 'image-original'));
      document.body.append(this.#dialog);
    }
    this.#closePreview();
    this.#dialog.querySelector('h2').textContent = row.image.name;
    const image = this.#dialog.querySelector('img'); image.alt = row.image.name; image.hidden = true;
    const status = this.#dialog.querySelector('p'); status.textContent = 'Loading original…';
    if (!this.#dialog.open) this.#dialog.showModal();
    const abort = new AbortController(); this.#preview = abort;
    try {
      const blob = await this.api().image(row.session, row.image.id, true, abort.signal);
      if (this.#preview !== abort || abort.signal.aborted) return;
      this.#original = URL.createObjectURL(blob);
      image.src = this.#original; image.hidden = false;
      status.textContent = `${row.image.width} × ${row.image.height} · ${(row.image.byte_len / 1024).toFixed(0)} KB`;
    } catch (error) {
      if (!abort.signal.aborted) status.textContent = 'Image unavailable. Close and try again.';
    }
  }
}

/** Show all of a command's output. It stays plain text. */
export async function openOutput(load) {
  const dialog = element('dialog', 'image-dialog output-dialog');
  dialog.setAttribute('aria-label', 'Full output');
  const close = element('button', 'image-close', 'Close');
  close.addEventListener('click', () => dialog.close());
  const status = element('p', 'meta', 'Loading…'); status.setAttribute('role', 'status');
  const output = element('pre', 'mono'); output.tabIndex = 0; output.hidden = true;
  dialog.append(element('h2', '', 'Full output'), close, status, output);
  dialog.addEventListener('close', () => dialog.remove());
  document.body.append(dialog);
  dialog.showModal();
  try {
    const {text, truncated} = await load();
    output.textContent = text; output.hidden = false;
    const lines = text.split('\n').length - text.endsWith('\n');
    status.textContent = (truncated ? 'First ' : '') + lines.toLocaleString() + (lines === 1 ? ' line' : ' lines')
      + (truncated ? '. The saved file has the rest.' : '');
  } catch (error) {
    status.textContent = error.status === 404 ? 'This output is no longer saved.' : 'Could not load the output. Close and try again.';
  }
}

/** Preserve remove-button focus while text streams or other drafts finish. */
export function renderImageDrafts(container, images, remove) {
  const keep = new Set(images.map(image => image.key));
  // After a removal the keyboard goes on with the next image.
  const removed = [...container.children].findIndex(row => !keep.has(row.dataset.key) && row.contains(document.activeElement));
  for (const row of [...container.children]) if (!keep.has(row.dataset.key)) row.remove();
  for (const image of images) {
    let row = [...container.children].find(row => row.dataset.key === image.key);
    if (!row) {
      row = element('div', 'image-draft'); row.dataset.key = image.key;
      const thumb = element('img', 'image-draft-thumb'); thumb.src = image.url; thumb.alt = image.name;
      const details = element('div', 'image-draft-details');
      details.append(element('span', 'image-name', image.name), element('span', 'meta'));
      const button = element('button', 'image-remove', '×');
      button.setAttribute('aria-label', `Remove image ${image.name}`);
      button.addEventListener('click', () => remove(image.key));
      row.append(thumb, details, button); container.append(row);
    }
    const label = image.error || (!image.data ? 'Preparing…' : `${(image.byteLength / 1024).toFixed(0)} KB`);
    const status = row.querySelector('.meta');
    if (status.textContent !== label) status.textContent = label;
    row.classList.toggle('failed', !!image.error);
  }
  container.hidden = !images.length;
  if (removed >= 0) {
    const left = container.querySelectorAll('.image-remove');
    (left[Math.min(removed, left.length - 1)] ?? container.closest('form')?.querySelector('.attach-image'))?.focus();
  }
}
