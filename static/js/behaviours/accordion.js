// Kernel behaviour `accordion` (docs/design/display.md, section 2): each lens
// group marked [data-behaviour="accordion"] gets a disclosure button in its
// heading. Without this module it is a headed section, open.
let next = 0;
for (const group of document.querySelectorAll('[data-behaviour="accordion"]')) {
  const heading = group.querySelector(".lens-group__label");
  if (!heading) continue;
  const body = document.createElement("div");
  body.id = `display-accordion-${next++}`;
  while (heading.nextSibling) body.append(heading.nextSibling);
  group.append(body);
  const button = document.createElement("button");
  button.type = "button";
  button.className = "lens-accordion__toggle";
  button.setAttribute("aria-controls", body.id);
  button.setAttribute("aria-expanded", "false");
  button.textContent = heading.textContent;
  heading.textContent = "";
  heading.append(button);
  body.hidden = true;
  button.addEventListener("click", () => {
    const open = button.getAttribute("aria-expanded") === "true";
    button.setAttribute("aria-expanded", String(!open));
    body.hidden = open;
  });
}
