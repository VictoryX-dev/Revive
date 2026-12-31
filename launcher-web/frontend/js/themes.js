// The launcher's colour themes. Each theme's colours are tokens in css/themes.css, picked by
// <html data-theme="...">; here are their names, the choice (kept for this launcher only) and the
// emblem in the theme's colours.
// Another theme: a block in css/themes.css, ONE line in THEMES, and its colours for the in-game menus
// in runtime/crates/vx-gpu/src/overlay/brand.rs (SKINS).
import { invoke } from './api.js';

/** id, name, and the two ends of the emblem's coloured part (top, bottom) and its light part. */
export const THEMES = [
  { id: 'red', name: 'ReVIve Red', logo: ['#F42A42', '#F42A42'], ink: '#F0F4FA' },
  { id: 'green', name: 'Emerald Green', logo: ['#76B900', '#76B900'], ink: '#F0F4FA' },
  { id: 'blue', name: 'Blissful Blue', logo: ['#1F9BF5', '#1F9BF5'], ink: '#F0F4FA' },
  { id: 'neon', name: 'Neon Nights', logo: ['#FF2E9A', '#22DDF5'], ink: '#F6EEFF' },
  { id: 'obsidian', name: 'Obsidian', logo: ['#8A93A3', '#8A93A3'], ink: '#F2F3F5' },
  { id: 'sunset', name: 'Sunset', logo: ['#FFB03A', '#FF4F7B'], ink: '#FFF4EC' },
  { id: 'violet', name: 'Ultraviolet', logo: ['#9B6BFF', '#9B6BFF'], ink: '#F2EFFC' },
];

const STORE = 'revive.theme';
const EMBLEM = 'assets/emblem.png';
/** The emblem file's own two colours: every pixel of it is a mix of them. */
const RED = [244, 42, 66];
const INK = [240, 244, 250];

const find = (id) => THEMES.find((x) => x.id === id);
const rgb = (hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));

function stored() {
  try { return localStorage.getItem(STORE); } catch { return null; }
}

let current = find(stored()) || THEMES[0];
let master = null; // the emblem's pixels, once read
const made = new Map(); // theme id -> data URL

export const theme = () => current.id;

/** The emblem's picture in a theme's colours (the file itself for the red one, or until it is read). */
export function logo(id = current.id) {
  const th = find(id) || THEMES[0];
  if (th === THEMES[0] || !master) return EMBLEM;
  if (!made.has(th.id)) {
    const { width, height } = master;
    const out = new ImageData(new Uint8ClampedArray(master.data), width, height);
    const [top, bottom, ink] = [...th.logo, th.ink].map(rgb);
    const p = out.data;
    for (let y = 0; y < height; y++) {
      const down = y / (height - 1);
      const colour = top.map((v, c) => v + (bottom[c] - v) * down);
      for (let i = y * width * 4, end = i + width * 4; i < end; i += 4) {
        if (!p[i + 3]) continue;
        const k = Math.min(1, Math.max(0, (INK[1] - p[i + 1]) / (INK[1] - RED[1]))); // how red it is
        for (let c = 0; c < 3; c++) p[i + c] = ink[c] + (colour[c] - ink[c]) * k;
      }
    }
    const canvas = document.createElement('canvas');
    canvas.width = width;
    canvas.height = height;
    canvas.getContext('2d').putImageData(out, 0, 0);
    made.set(th.id, canvas.toDataURL('image/png'));
  }
  return made.get(th.id);
}

function apply() {
  document.documentElement.dataset.theme = current.id;
  for (const img of document.querySelectorAll('img[data-logo]')) img.src = logo();
  // The window's icon on the taskbar (the exe's own icon stays as built).
  invoke('window_icon', { top: rgb(current.logo[0]), bottom: rgb(current.logo[1]) }).catch(() => {});
  // The game's own menus take it at their next start.
  invoke('launcher_theme', { id: current.id }).catch(() => {});
}

/** Picks a theme and keeps it for the next start; an unknown one is the red. */
export function setTheme(id) {
  current = find(id) || THEMES[0];
  try { localStorage.setItem(STORE, current.id); } catch { /* this window only */ }
  apply();
}

/** Reads the emblem and applies the kept theme: before the page draws, so no other colour shows first. */
export async function initTheme() {
  document.documentElement.dataset.theme = current.id;
  try {
    const img = new Image();
    await new Promise((done, failed) => { img.onload = done; img.onerror = failed; img.src = EMBLEM; });
    const canvas = document.createElement('canvas');
    canvas.width = img.naturalWidth;
    canvas.height = img.naturalHeight;
    const g = canvas.getContext('2d', { willReadFrequently: true });
    g.drawImage(img, 0, 0);
    master = g.getImageData(0, 0, canvas.width, canvas.height);
  } catch { /* the emblem keeps its own colours */ }
  apply();
}
