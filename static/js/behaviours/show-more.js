// Kernel behaviour `show_more` (docs/design/display.md, section 2): a
// trimmed text marked [data-behaviour="show_more"] shows its full version in
// place. Without this module the trimmed text is what is shown.
// The spread pager below carries the same behaviour name, so only a box
// that is itself a trimmed text is bound here, never a spread holding one.
for (const box of document.querySelectorAll('.look-trimmed[data-behaviour="show_more"]')) {
  const short = box.querySelector(".look-trimmed__short");
  const full = box.querySelector(".look-trimmed__full");
  const button = box.querySelector(".look-trimmed__toggle");
  if (!short || !full || !button) continue;
  const more = button.textContent;
  const less = box.dataset.lessLabel || "Show less";
  button.hidden = false;
  button.addEventListener("click", () => {
    const open = button.getAttribute("aria-expanded") === "true";
    button.setAttribute("aria-expanded", String(!open));
    short.hidden = !open;
    full.hidden = open;
    button.textContent = open ? more : less;
  });
}

// The spread pager `show_more` (docs/design/display.md, section 4): a spread
// marked [data-behaviour="show_more"][data-show-rows] shows its first rows
// and a button revealing the rest, which are already on the page. Without
// this module every row is shown and the button stays hidden.
for (const spread of document.querySelectorAll('[data-behaviour="show_more"][data-show-rows]')) {
  const rest = spread.querySelectorAll("[data-more]");
  const button = spread.querySelector(".spread-show-more__button");
  if (!rest.length || !button) continue;
  for (const row of rest) row.hidden = true;
  button.hidden = false;
  button.setAttribute("aria-expanded", "false");
  button.addEventListener("click", () => {
    for (const row of rest) row.hidden = false;
    button.setAttribute("aria-expanded", "true");
    button.hidden = true;
    // A list's map (`map.js`) gains the pins of the rows now on show.
    rest[0].dispatchEvent(new CustomEvent("display:rows-shown", { bubbles: true, detail: { rows: [...rest] } }));
    // Focus moves to the first row revealed, so a keyboard user is placed
    // where the new rows start.
    const first = rest[0];
    first.setAttribute("tabindex", "-1");
    first.focus();
  });
}
