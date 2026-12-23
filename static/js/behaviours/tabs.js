// Kernel behaviour `tabs` (docs/design/display.md, sections 2 and 4):
// headed sections become the WAI ARIA tabs pattern. Without this module
// they are headed sections one after another.
//
// Two kinds of markup are enhanced:
// - sibling lens groups marked [data-behaviour="tabs"], each heading
//   `.lens-group__label` a tab;
// - the tabs spread, [data-behaviour="tabs"][data-spread] holding
//   `.spread-tabs__section`s, each a `.spread-tabs__heading` over a
//   `.spread-tabs__panel`. `data-orientation` is "horizontal" or
//   "vertical", `data-activation` "manual" (arrows move focus, Enter or
//   Space shows) or "automatic" (arrows show), and below
//   `data-accordion-below` CSS pixels the sections are drawn as the
//   accordion instead (0: never).
//
// A tab list is a `tablist` of `tab` buttons with `aria-selected` and
// `aria-controls`, each panel a `tabpanel` labelled by its tab; only the
// selected tab is in the tab order. Left and Right (Up and Down when
// vertical) move between tabs, wrapping, reversed on right to left pages;
// Home and End go to the first and last.
import { disclose, undisclose } from "./accordion.js";

let next = 0;

/**
 * Make `panels` one tab list whose tabs read `labels`, inserted before the
 * first panel. Returns a function that takes it apart again.
 */
function tabList(panels, headings, options) {
  const vertical = options.orientation === "vertical";
  const automatic = options.activation === "automatic";
  const list = document.createElement("div");
  list.setAttribute("role", "tablist");
  list.className = options.listClass;
  if (vertical) list.setAttribute("aria-orientation", "vertical");
  if (options.label) list.setAttribute("aria-label", options.label);
  const tabs = panels.map((panel, index) => {
    const id = `display-tab-${next++}`;
    const heading = headings[index];
    const tab = document.createElement("button");
    tab.type = "button";
    tab.id = `${id}-tab`;
    tab.className = options.tabClass;
    tab.setAttribute("role", "tab");
    if (!panel.id) panel.id = `${id}-panel`;
    tab.setAttribute("aria-controls", panel.id);
    tab.textContent = heading ? heading.textContent.trim() : String(index + 1);
    panel.setAttribute("role", "tabpanel");
    panel.setAttribute("aria-labelledby", tab.id);
    panel.tabIndex = 0;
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
      const rtl = getComputedStyle(list).direction === "rtl";
      const keys = vertical
        ? { ArrowDown: 1, ArrowUp: -1 }
        : { ArrowRight: rtl ? -1 : 1, ArrowLeft: rtl ? 1 : -1 };
      let to;
      if (event.key in keys) to = (i + keys[event.key] + tabs.length) % tabs.length;
      else if (event.key === "Home") to = 0;
      else if (event.key === "End") to = tabs.length - 1;
      else return;
      event.preventDefault();
      if (automatic) {
        select(to);
      } else {
        // Manual activation: focus moves and takes the tab order with it;
        // Enter or Space (the button's click) shows the panel.
        tabs.forEach((t, n) => {
          t.tabIndex = n === to ? 0 : -1;
        });
      }
      tabs[to].focus();
    });
  });
  // Focus leaving the tab list gives the tab stop back to the selected
  // tab, so Tab and Shift+Tab come back into the list on the tab whose
  // panel is shown, wherever manual activation had moved the focus.
  list.addEventListener("focusout", (event) => {
    if (event.relatedTarget && list.contains(event.relatedTarget)) return;
    tabs.forEach((tab) => {
      tab.tabIndex = tab.getAttribute("aria-selected") === "true" ? 0 : -1;
    });
  });
  panels[0].before(list);
  select(Math.min(Math.max(0, options.selected || 0), tabs.length - 1));
  const undo = () => {
    list.remove();
    panels.forEach((panel, index) => {
      panel.hidden = false;
      panel.removeAttribute("role");
      panel.removeAttribute("aria-labelledby");
      panel.removeAttribute("tabindex");
      if (headings[index]) headings[index].classList.remove("visually-hidden");
    });
  };
  undo.tabs = tabs;
  return undo;
}

// Lens groups: each run of sibling groups is one tab list.
const seen = new Set();
for (const first of document.querySelectorAll('[data-behaviour="tabs"]:not([data-spread])')) {
  if (seen.has(first)) continue;
  const panels = [first];
  let sibling = first.nextElementSibling;
  while (sibling && sibling.matches('[data-behaviour="tabs"]:not([data-spread])')) {
    panels.push(sibling);
    sibling = sibling.nextElementSibling;
  }
  panels.forEach((panel) => seen.add(panel));
  tabList(
    panels,
    panels.map((panel) => panel.querySelector(".lens-group__label")),
    { orientation: "horizontal", activation: "automatic", listClass: "lens-tabs", tabClass: "" },
  );
}

// The tabs spread: a tab list, or below its breakpoint the accordion; it
// changes when the width crosses the breakpoint.
for (const box of document.querySelectorAll('[data-behaviour="tabs"][data-spread]')) {
  if (box.dataset.enhanced) continue;
  box.dataset.enhanced = "true";
  const sections = [...box.querySelectorAll(":scope > .spread-tabs__section")];
  if (!sections.length) continue;
  const headings = sections.map((s) => s.querySelector(".spread-tabs__heading"));
  const panels = sections.map((s) => s.querySelector(".spread-tabs__panel"));
  const below = Number(box.dataset.accordionBelow) || 0;
  const wide = below > 0 ? window.matchMedia(`(min-width: ${below}px)`) : null;
  let undo = null;
  // The controls drawn now, one per section: the tabs or the accordion's
  // buttons. Crossing the breakpoint keeps the section shown and, when
  // one of them had the focus, gives it to the same section's control.
  let controls = [];
  let shown = 0;
  const draw = () => {
    const focused = controls.indexOf(document.activeElement);
    if (box.dataset.mode === "tabs") {
      shown = Math.max(0, controls.findIndex((tab) => tab.getAttribute("aria-selected") === "true"));
    } else if (box.dataset.mode === "accordion") {
      // The open section with the focus, else the first open one.
      const isOpen = (button) => button && button.getAttribute("aria-expanded") === "true";
      const open = isOpen(controls[focused]) ? focused : controls.findIndex(isOpen);
      if (open >= 0) shown = open;
    }
    if (undo) undo();
    if (!wide || wide.matches) {
      box.dataset.mode = "tabs";
      undo = tabList(sections, headings, {
        orientation: box.dataset.orientation,
        activation: box.dataset.activation,
        label: box.getAttribute("aria-label"),
        listClass: "spread-tabs__list",
        tabClass: "spread-tabs__tab",
        selected: shown,
      });
      controls = undo.tabs;
    } else {
      box.dataset.mode = "accordion";
      const labelled = sections.length <= 6;
      sections.forEach((section) => {
        section.hidden = false;
      });
      // Ids of this module's own: a page that also attaches the accordion
      // links it with a version and this import has none, so the browser
      // holds two accordion modules, each counting its panels from 0.
      panels.forEach((panel) => {
        if (panel && !panel.id) panel.id = `display-tab-${next++}-section`;
      });
      controls = headings.map((heading, index) =>
        heading && panels[index] ? disclose(heading, panels[index], index === shown, labelled) : null,
      );
      undo = () => {
        headings.forEach((heading, index) => {
          if (heading && panels[index]) undisclose(heading, panels[index]);
        });
      };
    }
    if (focused >= 0 && controls[focused]) controls[focused].focus();
  };
  draw();
  if (wide) wide.addEventListener("change", draw);
}
