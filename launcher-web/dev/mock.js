// The mock backend for the browser preview: window.__REVIVE_MOCK__ = { invoke, listen }.
// Each page's command handlers are in dev/mock/<page>.js: ONE import line per page below.
import shell from './mock/shell.js';
import play from './mock/play.js';
import warmup from './mock/warmup.js';
import mods from './mock/mods.js';
import settings from './mock/settings.js';
import tools from './mock/tools.js';
import help from './mock/help.js';
import keys from './mock/keys.js';

const handlers = Object.assign({}, shell, play, warmup, mods, settings, tools, help, keys);
const listeners = {};

window.__REVIVE_MOCK__ = {
  async invoke(cmd, args) {
    const h = handlers[cmd];
    await new Promise((r) => setTimeout(r, 40));
    if (!h) {
      console.warn('mock: no handler for', cmd, args);
      return null;
    }
    return h(args || {}, mock);
  },
  listen(name, fn) {
    (listeners[name] ||= []).push(fn);
    return Promise.resolve(() => {});
  },
};

/** Handlers get `mock` too: mock.emit('toast', { text, kind }) and the shared state. */
const mock = {
  emit(name, payload) { (listeners[name] || []).forEach((f) => f(payload)); },
  toast(text, kind = 'ok') { mock.emit('toast', { text, kind }); },
  state: {},
};
