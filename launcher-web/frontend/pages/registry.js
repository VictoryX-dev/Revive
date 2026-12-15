// The pages in the sidebar's order (their number keys 1-7): ONE line per page.
// load() imports the page's module (pages/<id>.js), which exports mount(el, api, opts).
// global: true calls the module's global(api) once at the start (drop handlers, dialogs).
export const PAGES = [
  { id: 'play', name: 'Play', icon: 'play', tip: 'Start the game and see if anything needs a look.', global: true, load: () => import('./play.js') },
  { id: 'warmup', name: 'Warm-up', icon: 'flame', tip: 'The pipelines the game builds once for your graphics card.', load: () => import('./warmup.js') },
  { id: 'mods', name: 'Mods', icon: 'cube', tip: 'Mod files the game loads at its start.', global: true, load: () => import('./mods.js') },
  { id: 'settings', name: 'Settings', icon: 'sliders', tip: 'Picture, performance, controls and the launcher\'s options.', global: true, load: () => import('./settings.js') },
  { id: 'keys', name: 'Key bindings', icon: 'pad', tip: 'Your keyboard and mouse: which key does what, and the mouse\'s speed.', load: () => import('./keys.js') },
  { id: 'tools', name: 'Tools', icon: 'toolbox', tip: 'Fixes, crash reports and logs, saves, this PC, advanced options.', global: true, load: () => import('./tools.js') },
  { id: 'help', name: 'Help & about', icon: 'help', tip: 'Versions, updates, shortcuts and where to get help.', global: true, load: () => import('./help.js') },
];
