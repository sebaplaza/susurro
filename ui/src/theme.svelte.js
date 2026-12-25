// Color theme: follows the system until the user picks light or dark.

const THEME_KEY = 'susurro.theme';
export const THEMES = ['light', 'dark', 'system'];

function initial() {
  try {
    const saved = localStorage.getItem(THEME_KEY);
    if (THEMES.includes(saved)) return saved;
  } catch {}
  return 'system';
}

export const theme = $state({ mode: initial() });
apply(theme.mode);

/** `data-theme` on <html> selects the palette in app.css; without it, the system decides. */
function apply(mode) {
  if (mode === 'system') delete document.documentElement.dataset.theme;
  else document.documentElement.dataset.theme = mode;
}

export function setTheme(mode) {
  if (!THEMES.includes(mode)) return;
  theme.mode = mode;
  apply(mode);
  try {
    localStorage.setItem(THEME_KEY, mode);
  } catch {}
}
