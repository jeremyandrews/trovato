// Kernel behaviour `show_more` (docs/design/display.md, section 2): a
// trimmed text marked [data-behaviour="show_more"] shows its full version in
// place. Without this module the trimmed text is what is shown.
for (const box of document.querySelectorAll('[data-behaviour="show_more"]')) {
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
