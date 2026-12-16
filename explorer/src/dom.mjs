// A small DOM builder. Text is always added as text nodes, never parsed as HTML, so a
// value from a link or from Swarm cannot inject markup.

/** An element `tag` with `attrs` (`on…` functions become listeners; null and false are left out) and `children`. */
export function h(tag, attrs = {}, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs ?? {})) {
    if (v === null || v === undefined || v === false) continue;
    if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2), v);
    else if (k === 'value') el.value = v;
    else el.setAttribute(k, v === true ? '' : String(v));
  }
  for (const c of children.flat(Infinity)) {
    if (c === null || c === undefined || c === false) continue;
    el.append(c instanceof Node ? c : document.createTextNode(String(c)));
  }
  return el;
}

/** Removes every child of `el`. */
export function clear(el) {
  while (el.firstChild) el.firstChild.remove();
}

/**
 * Gives every cell of `table`'s body the text of its column's header as `data-label`, so a
 * narrow screen can show each row as a card of labelled values (style.css, *Phones*). A
 * cell that spans several columns (a top-up form under its batch) gets none. Returns `table`.
 */
export function labelCells(table) {
  const heads = [...table.querySelectorAll('thead th')].map((th) => th.textContent);
  for (const tr of table.querySelectorAll('tbody tr')) {
    [...tr.children].forEach((td, i) => {
      if (td.colSpan === 1) td.setAttribute('data-label', heads[i] ?? '');
    });
  }
  return table;
}
