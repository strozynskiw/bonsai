// Theme preferences are cosmetic and local to this browser address.
export const THEME_KEY = 'bonsai.theme';
export const THEMES = [['system', 'System'], ['light', 'Light'], ['dark', 'Dark']];

/** The first choice is also the fallback when the setting is unavailable. */
export function preference(key, choices) {
  function normalize(value) {
    return choices.some(([id]) => id === value) ? value : choices[0][0];
  }
  function load(storage) {
    try { return normalize((storage ?? globalThis.localStorage).getItem(key)); }
    catch { return choices[0][0]; }
  }
  function save(value, storage) {
    const next = normalize(value);
    (storage ?? globalThis.localStorage).setItem(key, next);
    return next;
  }
  return { normalize, load, save };
}

export const { normalize: normalizeTheme, load: loadTheme, save: saveTheme } = preference(THEME_KEY, THEMES);

export function resolveTheme(preference, systemDark) {
  const value = normalizeTheme(preference);
  return value === 'system' ? systemDark ? 'dark' : 'light' : value;
}

export class ThemeController {
  constructor(changed) {
    this.changed = changed;
    this.preference = loadTheme();
    this.system = window.matchMedia('(prefers-color-scheme: dark)');
    this.system.addEventListener('change', () => this.apply());
    window.addEventListener('storage', (event) => {
      if (event.key !== THEME_KEY && event.key !== null) return;
      this.preference = loadTheme();
      this.apply();
    });
    this.apply();
  }

  set(value) {
    this.preference = saveTheme(value);
    this.apply();
  }

  apply() {
    document.documentElement.dataset.theme = resolveTheme(this.preference, this.system.matches);
    this.changed();
  }
}
