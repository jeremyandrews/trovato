// Kernel behaviour `tabs` (docs/design/display.md, section 2): sibling lens
// groups marked [data-behaviour="tabs"] become one tab list, each group's
// heading its tab. Without this module they are headed sections.
let next = 0;
const seen = new Set();
for (const first of document.querySelectorAll('[data-behaviour="tabs"]')) {
  if (seen.has(first)) continue;
  const panels = [first];
  let sibling = first.nextElementSibling;
  while (sibling && sibling.matches('[data-behaviour="tabs"]')) {
    panels.push(sibling);
    sibling = sibling.nextElementSibling;
  }
  panels.forEach((panel) => seen.add(panel));
  const list = document.createElement("div");
  list.setAttribute("role", "tablist");
  list.className = "lens-tabs";
  const tabs = panels.map((panel, index) => {
    const id = `display-tab-${next++}`;
    const heading = panel.querySelector(".lens-group__label");
    const tab = document.createElement("button");
    tab.type = "button";
    tab.id = `${id}-tab`;
    tab.setAttribute("role", "tab");
    tab.setAttribute("aria-controls", `${id}-panel`);
    tab.textContent = heading ? heading.textContent : String(index + 1);
    panel.id = `${id}-panel`;
    panel.setAttribute("role", "tabpanel");
    panel.setAttribute("aria-labelledby", tab.id);
    if (heading) heading.classList.add("visually-hidden");
    list.append(tab);
    return tab;
  });
  const select = (chosen) => {
    tabs.forEach((tab, i) => {
      const on = i === chosen;
      tab.setAttribute("aria-selected", String(on));
      tab.tabIndex = on ? 0 : -1;
      panels[i].hidden = !on;
    });
  };
  tabs.forEach((tab, i) => {
    tab.addEventListener("click", () => select(i));
    tab.addEventListener("keydown", (event) => {
      const step = { ArrowRight: 1, ArrowLeft: -1 }[event.key];
      if (step === undefined) return;
      const to = (i + step + tabs.length) % tabs.length;
      select(to);
      tabs[to].focus();
    });
  });
  first.before(list);
  select(0);
}
