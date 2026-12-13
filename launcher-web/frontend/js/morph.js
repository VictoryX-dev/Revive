// A small DOM morph: patches `el` to match `html` in place, so focus, scroll, running CSS
// transitions (toggles, segmented controls) and entrance animations survive a re-render.
// Children are matched by `data-key` (or id) when they have one, else by position.

export function morph(el, html) {
  const next = document.createElement(el.tagName);
  next.innerHTML = html;
  patchChildren(el, next);
}

function key(n) {
  return n.nodeType === 1 ? n.getAttribute('data-key') || n.id || null : null;
}

function same(a, b) {
  return a.nodeType === b.nodeType && a.nodeName === b.nodeName && key(a) === key(b);
}

function patchChildren(from, to) {
  const keyed = new Map();
  for (const c of from.childNodes) {
    const k = key(c);
    if (k) keyed.set(k, c);
  }
  let cur = from.firstChild;
  for (const want of Array.from(to.childNodes)) {
    const k = key(want);
    let match = null;
    if (k && keyed.has(k)) match = keyed.get(k);
    else if (cur && !key(cur) && same(cur, want)) match = cur;
    if (match) {
      if (match !== cur) from.insertBefore(match, cur);
      else cur = cur.nextSibling;
      patch(match, want);
    } else {
      from.insertBefore(want, cur);
    }
  }
  while (cur) {
    const n = cur.nextSibling;
    from.removeChild(cur);
    cur = n;
  }
}

function patch(a, b) {
  if (a.nodeType === 3 || a.nodeType === 8) {
    if (a.nodeValue !== b.nodeValue) a.nodeValue = b.nodeValue;
    return;
  }
  if (a.hasAttribute('data-keep')) return; // owned by a script (a log view, a chart)
  for (const { name, value } of Array.from(b.attributes)) {
    if (a.getAttribute(name) !== value) a.setAttribute(name, value);
  }
  for (const { name } of Array.from(a.attributes)) {
    if (!b.hasAttribute(name)) a.removeAttribute(name);
  }
  if (a.tagName === 'INPUT' || a.tagName === 'TEXTAREA') {
    if (document.activeElement !== a && a.value !== b.value) a.value = b.value ?? '';
    if (a.type === 'checkbox') a.checked = b.hasAttribute('checked');
    return;
  }
  patchChildren(a, b);
}
