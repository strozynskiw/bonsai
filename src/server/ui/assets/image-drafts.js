// Image drafts stay in memory and belong to the session where they were added.
export const MAX_IMAGES = 4;
export const MAX_IMAGE_BYTES = 5 * 1024 * 1024;
export const MAX_MESSAGE_IMAGE_BYTES = 10 * 1024 * 1024;
const TYPES = new Set(['image/png', 'image/jpeg', 'image/webp']);

export function attachmentError(files, existing = []) {
  if (existing.length + files.length > MAX_IMAGES) return 'Attach up to four images.';
  if (files.some(file => !TYPES.has(file.type))) return 'Use static PNG, JPEG or WebP images.';
  if (files.some(file => !file.size || file.size > MAX_IMAGE_BYTES)) return 'Each image must be 5 MB or smaller.';
  if (files.reduce((sum, file) => sum + file.size, 0) + existing.reduce((sum, file) => sum + file.byteLength, 0) > MAX_MESSAGE_IMAGE_BYTES) return 'Attach up to 10 MB per message.';
  return '';
}

export function attachmentPolicy(images, supportsImages) {
  if (!images.length) return '';
  if (supportsImages === false) return 'This model does not support images. Choose a vision model or remove the attachments.';
  if (images.some(image => image.error)) return 'Remove failed attachments and try adding them again.';
  if (images.some(image => !image.data)) return 'Preparing images…';
  return '';
}

function readData(file) {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result).split(',')[1]);
    reader.onerror = () => reject(new Error('Could not read this image.'));
    reader.onabort = () => reject(new Error('Image read cancelled.'));
    reader.readAsDataURL(file);
  });
}

export class ImageDrafts {
  #sessions = new Map();
  constructor(changed, read = readData, urls = URL) {
    this.changed = changed; this.read = read; this.urls = urls;
  }
  list(id) { return this.#sessions.get(id) ?? []; }
  ids() { return this.#sessions.keys(); }

  async add(id, files) {
    const existing = this.list(id);
    const error = attachmentError(files, existing);
    if (error) return error;
    const added = files.map(file => ({ key: crypto.randomUUID(),
      name: Array.from((file.name || 'Pasted image.png').replace(/[\x00-\x1f\x7f-\x9f]/g, '')).slice(0, 128).join('') || 'Image',
      mimeType: file.type, byteLength: file.size,
      url: this.urls.createObjectURL(file), data: null, error: '' }));
    this.#sessions.set(id, [...existing, ...added]);
    this.changed();
    await Promise.all(added.map(async (image, index) => {
      try {
        const data = await this.read(files[index]);
        if (this.list(id).includes(image)) image.data = data;
      } catch {
        if (this.list(id).includes(image)) image.error = 'Could not read this image.';
      }
      this.changed();
    }));
    return '';
  }

  remove(id, keys) {
    const removed = new Set(keys);
    const keep = this.list(id).filter(image => {
      if (!removed.has(image.key)) return true;
      this.urls.revokeObjectURL(image.url);
      return false;
    });
    if (keep.length) this.#sessions.set(id, keep); else this.#sessions.delete(id);
    this.changed();
  }
}
