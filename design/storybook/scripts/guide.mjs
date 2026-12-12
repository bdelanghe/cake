// A component's guidance (one entry of guide.json, which `cake ui parts` writes) as html: the same
// text for its story and for the accessibility check.
export function htmlEscape(s) {
  return s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
}

export const KINDS = ["when to use", "do", "don't"];

export function guideHtml(guide) {
  const lines = (kind) =>
    guide.lines
      .filter((l) => l.kind === kind)
      .map(
        (l) =>
          `<li>${htmlEscape(l.says)}${l.derived ? " (derived)" : ""} ` +
          `<span class="cake-story-caption">From <code>${htmlEscape(l.from.file)}</code>: ${htmlEscape(l.from.words)}</span></li>`,
      )
      .join("");
  return (
    '<div class="cake-story cake-doc">' +
    `<h1>${htmlEscape(guide.name)}: when and how</h1>` +
    "<p>Each line comes from a rule or from code that holds it. One marked derived follows from its source, which does not say it in so many words.</p>" +
    KINDS.map((k) => `<h2>${k[0].toUpperCase()}${htmlEscape(k.slice(1))}</h2><ul>${lines(k)}</ul>`).join("") +
    "</div>"
  );
}

// A part whose fragment is a bare list item, as the page writes it inside its own list, and the list a story (and the
// accessibility check) puts around it so the item is not an orphan: the page's own list for that part.
export const LISTS = {
  "slice-card": { open: '<ul class="slices" role="list">', close: "</ul>" },
};

/** A part's fragment as it stands on a page: inside its list when it is a list item, else as it is. */
export function inList(name, html) {
  const list = LISTS[name];
  return list ? list.open + html + list.close : html;
}
