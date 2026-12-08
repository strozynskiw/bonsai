// Theme preferences are cosmetic and local to this browser address.
export const THEME_KEY = 'bonsai.theme';
export const THEMES = [['system', 'System'], ['light', 'Light'], ['dark', 'Dark']];

export function normalizeTheme(value) {
  return value === 'light' || value === 'dark' ? value : 'system';
}

export function resolveTheme(preference, systemDark) {
  const value = normalizeTheme(preference);
  return value === 'system' ? systemDark ? 'dark' : 'light' : value;
}

export function loadTheme(storage) {
  try { return normalizeTheme((storage ?? globalThis.localStorage).getItem(THEME_KEY)); }
  catch { return 'system'; }
}

export function saveTheme(value, storage) {
  const preference = normalizeTheme(value);
  (storage ?? globalThis.localStorage).setItem(THEME_KEY, preference);
  return preference;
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
