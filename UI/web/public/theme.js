// Apply the theme before first paint so a dark-mode visitor never sees a white
// flash. Mirrors ThemeProvider (src/theme.tsx). Loaded from <head> as a file:
// the CSP (script-src 'self') blocks inline scripts.
(function () {
  try {
    var t = localStorage.getItem('huntwell.theme') || 'system';
    // The colour themes (PALETTES in src/theme.tsx): which exist, which are dark.
    var palettes = ['ocean', 'forest', 'sunset', 'grape', 'rose', 'slate', 'midnight', 'nebula', 'abyss', 'ember', 'terminal'];
    var darkOnes = ['midnight', 'nebula', 'abyss', 'ember', 'terminal'];
    var palette = palettes.indexOf(t) >= 0 ? t : '';
    var dark = t === 'dark' || darkOnes.indexOf(t) >= 0 || (t === 'system' && window.matchMedia('(prefers-color-scheme: dark)').matches);
    document.documentElement.dataset.theme = dark ? 'dark' : 'light';
    if (palette) document.documentElement.dataset.palette = palette;
  } catch (e) {}
})();
