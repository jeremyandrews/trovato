// Kernel behaviour `map` (docs/design/display.md, "Maps"): a list of places,
// `[data-behaviour="map"]`, becomes a movable, zoomable map with a marker
// for each, drawn with Leaflet (static/vendor/leaflet/, loaded by this
// module, only on a page with a map and only when a map comes near the
// window). Leaflet's address is the one the kernel writes, with its
// version, beside the tile server.
//
// The markup is the contract the `map` look writes and a plugin's page may
// write too: a region named for screen readers (`aria-label`) holding a list
// `.map__places` of `.map__place` items, each with `data-lat`, `data-lon`,
// an optional `data-number`, its name in `.map__name` and, optionally, the
// place's "open in maps" menu (`details[data-behaviour="open_in_maps"]`).
// The words are the region's `data-label-*` attributes, else the page's
// translated table (`window.trovatoText`). Without this module, and with
// maps switched off, the list is what the visitor sees.
//
// The tile server is never read from the map's markup: the kernel writes it
// once, in `template[data-trovato-map-tiles]`, on a page with a map, and the
// page's Content Security Policy allows images from that server alone.
//
// - The map opens showing all its places, or one place at the zoom of
//   `data-zoom` (a street, by default).
// - Zoom buttons, double click, pinch and the keyboard (focus the map, then
//   the arrow keys, + and -) move it; the mouse wheel scrolls the page.
// - The attribution is always shown.
// - A marker is a button named for its place. It opens a popup holding the
//   place's menu, a copy of the list's, open, with the same links. The
//   popup's content is kept out of Leaflet's click and scroll handling
//   (`L.DomEvent.disableClickPropagation`), and nothing here calls
//   `preventDefault` on a click inside it, so its links navigate
//   ("Reusing the menu in a map spread plugin").
// - When tiles fail to load the map says so once; markers and links work.
// - With reduced motion asked for, nothing animates: zooms, pans (the
//   keyboard's and a popup's too) and the glide after a drag.
// - Maps in rows a pager appends later (`display:rows-added`) are watched
//   as the page's first ones are.
//
// A list with its map (docs/design/display.md, "A list with its map"): a map
// whose nearest `[data-map-list]` ancestor also holds cards, `[data-map-card]`,
// takes its places from them instead of a list of its own, in the `map`
// spread and on a plugin's page alike. A card has `data-lat` and `data-lon`
// (none: it has no pin), `data-name`, an optional `data-number`, and a button
// `[data-map-show]`; the map and those buttons are `hidden` in the markup, so
// without this module no map is offered.
//
// - One place of the map is selected at a time, the first when it is drawn:
//   its pin and its card have `aria-current="true"`, and a line under the map
//   (a polite live region) names it.
// - "Show on map" centres the pin and brings the map into view; choosing a
//   pin scrolls its card into view. A pin here opens no popup: the card holds
//   the place's menu.
// - Pins that would overlap are drawn just far enough apart to tap, worked
//   out again on each zoom and selection; the selected one never leaves its
//   place (`separate`).
// - Cards a pager appends or reveals (`display:rows-added`,
//   `display:rows-shown`) gain their pins, and the map moves to show them.

const MAP = '[data-behaviour="map"]';
const MENU = 'details[data-behaviour="open_in_maps"]';
const LIST = "[data-map-list]";
const CARD = "[data-map-card]";

const tr = (source) => (typeof window.trovatoText === "function" ? window.trovatoText(source) : source);

/** A word from the map's own attributes, else the translated table. */
const word = (element, key, source) => element.dataset[key] || tr(source);

/**
 * The tile server the kernel wrote for this page, with the address of
 * Leaflet it serves, or null (maps off).
 */
function tileServer() {
  const all = document.querySelectorAll("template[data-trovato-map-tiles]");
  const found = all[all.length - 1];
  if (!found || !found.dataset.url || !found.dataset.leaflet) return null;
  return {
    leaflet: found.dataset.leaflet,
    url: found.dataset.url,
    attribution: found.dataset.attribution || "",
    link: found.dataset.attributionUrl || "",
  };
}

let loading = null;

/** Leaflet, loaded once from the site, at the address the kernel wrote. */
function leaflet(address) {
  if (window.L) return Promise.resolve(window.L);
  loading ??= new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = address;
    script.onload = () => (window.L ? resolve(window.L) : reject(new Error("Leaflet did not load")));
    script.onerror = () => reject(new Error("Leaflet did not load"));
    document.head.append(script);
  });
  return loading;
}

/** The attribution as Leaflet wants it, HTML, built from text. */
function attributionHtml(server) {
  const element = document.createElement(server.link ? "a" : "span");
  element.textContent = server.attribution;
  if (server.link) {
    element.href = server.link;
    element.rel = "noopener";
  }
  return element.outerHTML;
}

/**
 * The list a map is tied to, or null. A map drawn inside a card is that
 * card's own, not its list's.
 */
function listOf(root) {
  const around = root.parentElement?.closest(`${LIST}, ${CARD}`);
  return around?.matches(LIST) ? around : null;
}

/** The cards of a list, those of a list inside it left out. */
const cardsOf = (list) => [...list.querySelectorAll(CARD)].filter((card) => card.closest(LIST) === list);

/**
 * The places of a map that hold a point in range: its own list's, or those
 * of the cards on show in the list it is tied to.
 */
function places(root) {
  const list = listOf(root);
  const items = list
    ? cardsOf(list).filter((card) => !card.closest("[hidden]"))
    : [...root.querySelectorAll(".map__places > .map__place")];
  return items
    .map((item) => ({
      item,
      lat: Number.parseFloat(item.dataset.lat),
      lon: Number.parseFloat(item.dataset.lon),
      number: item.dataset.number || "",
      name: (item.dataset.name || item.querySelector(".map__name")?.textContent || "").trim(),
    }))
    .filter((p) => Number.isFinite(p.lat) && Number.isFinite(p.lon) && Math.abs(p.lat) <= 90 && Math.abs(p.lon) <= 180);
}

/** A marker: a button named for its place, with its number when it has one. */
function markerButton(place) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = place.number ? "map__marker map__marker--numbered" : "map__marker";
  if (place.number) {
    const number = document.createElement("span");
    number.className = "map__marker-number";
    number.textContent = place.number;
    button.append(number);
  }
  const name = document.createElement("span");
  name.className = "visually-hidden";
  name.textContent = place.number ? ` ${place.name}` : place.name;
  button.append(name);
  return button;
}

/** A popup's content: the place's menu, open, or its name alone. */
function popupContent(L, place) {
  const content = document.createElement("div");
  content.className = "map__popup";
  const menu = place.item.querySelector(MENU);
  if (menu) {
    // Opened each time the popup opens (`popupopen` below).
    content.append(menu.cloneNode(true));
  } else {
    const name = document.createElement("p");
    name.className = "map__popup-name";
    name.textContent = place.name;
    content.append(name);
  }
  // Leaflet must not take clicks or the wheel from inside the popup: its
  // links navigate. Stopping propagation here is fine; preventing the
  // default would not be.
  L.DomEvent.disableClickPropagation(content);
  L.DomEvent.disableScrollPropagation(content);
  return content;
}

const reducedMotion = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

/** The box a map is drawn in, the first thing in its region. */
function canvasIn(root) {
  const canvas = document.createElement("div");
  canvas.className = "map__canvas";
  canvas.setAttribute("role", "group");
  canvas.setAttribute("aria-label", root.getAttribute("aria-label") || tr("Map"));
  root.prepend(canvas);
  return canvas;
}

/** The map itself in `canvas`: its controls, attribution and tiles. */
function createMap(L, root, canvas, server, reduced) {
  const map = L.map(canvas, {
    scrollWheelZoom: false,
    doubleClickZoom: true,
    touchZoom: true,
    keyboard: true,
    zoomControl: false,
    attributionControl: false,
    zoomAnimation: !reduced,
    fadeAnimation: !reduced,
    markerZoomAnimation: !reduced,
    inertia: !reduced,
  });
  if (reduced) {
    // Leaflet animates a pan unless told not to, and its keyboard and popup
    // pans do not tell it: every pan here jumps.
    const panBy = map.panBy;
    map.panBy = function (offset, options) {
      return panBy.call(this, offset, { ...options, animate: false });
    };
  }
  L.control
    .zoom({
      zoomInTitle: word(root, "labelZoomIn", "Zoom in"),
      zoomOutTitle: word(root, "labelZoomOut", "Zoom out"),
    })
    .addTo(map);
  L.control.attribution({ prefix: false }).addAttribution(attributionHtml(server)).addTo(map);

  const tiles = L.tileLayer(server.url, { maxZoom: 19 });
  let said = false;
  tiles.on("tileerror", () => {
    if (said) return;
    said = true;
    const note = document.createElement("p");
    note.className = "map__note";
    note.setAttribute("role", "status");
    note.textContent = word(
      root,
      "labelTilesFailed",
      "The map's background could not be loaded. The places and their links still work.",
    );
    canvas.after(note);
  });
  tiles.addTo(map);
  return map;
}

/** The map moved to show all of `found`, or its one place. */
function fit(L, map, root, found) {
  if (found.length === 1) {
    const zoom = Number.parseInt(root.dataset.zoom, 10);
    map.setView([found[0].lat, found[0].lon], Number.isFinite(zoom) ? Math.min(Math.max(zoom, 1), 19) : 15);
  } else {
    const bounds = L.latLngBounds(found.map((p) => [p.lat, p.lon]));
    // Clear of the zoom buttons (top left) and the attribution (bottom
    // right), so no marker lies under a control.
    map.fitBounds(bounds, { paddingTopLeft: [72, 72], paddingBottomRight: [48, 48], maxZoom: 17 });
  }
}

/** A marker for each place, opening a popup with the place's menu. */
function drawPopups(L, map, root, canvas, found) {
  const close = word(root, "labelClose", "Close");
  let byKeyboard = false;
  for (const place of found) {
    const button = markerButton(place);
    const icon = L.divIcon({
      html: button,
      className: "map__pin",
      iconSize: [32, 32],
      iconAnchor: [16, 16],
      popupAnchor: [0, -14],
    });
    const marker = L.marker([place.lat, place.lon], { icon, keyboard: false, title: "", riseOnHover: true });
    // Built when the popup first opens, then kept: a map of many places
    // copies no menu the visitor never opens.
    let content = null;
    const popupFor = () => {
      if (content) return content;
      content = popupContent(L, place);
      // Escape inside the popup closes it and puts focus back on its marker.
      content.addEventListener("keydown", (key) => {
        if (key.key !== "Escape") return;
        marker.closePopup();
        button.focus();
      });
      return content;
    };
    marker.bindPopup(popupFor, { maxWidth: 300, autoPanPadding: [16, 16] });
    button.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") byKeyboard = true;
    });
    // Leaflet reads Enter on a marker as a click of its own; the button's
    // native click follows, and the two would open and close the popup at
    // once. The button's click is the one kept.
    button.addEventListener("keypress", (event) => {
      if (event.key === "Enter" || event.key === " ") event.stopPropagation();
    });
    marker.on("popupopen", (event) => {
      button.setAttribute("aria-expanded", "true");
      const popup = event.popup;
      const closeButton = popup.getElement()?.querySelector(".leaflet-popup-close-button");
      if (closeButton) {
        closeButton.setAttribute("aria-label", close);
        closeButton.title = close;
      }
      // After the click that opened the popup has reached the document,
      // where the maps menu module closes every open menu outside the
      // one clicked: then the popup's menu opens, the popup is measured
      // again for its open menu (no taller than the map, scrolling inside
      // when it must, and moved into view), and it takes focus when the
      // keyboard opened it.
      const keyboard = byKeyboard;
      byKeyboard = false;
      window.setTimeout(() => {
        const copy = popupFor().querySelector(MENU);
        if (copy) copy.open = true;
        popup.options.maxHeight = Math.max(96, canvas.clientHeight - 64);
        if (popup.isOpen()) popup.update();
        if (keyboard) (popupFor().querySelector(".look-maps__links a[href]") || popupFor().querySelector("summary"))?.focus();
      }, 0);
    });
    marker.on("popupclose", (event) => {
      button.setAttribute("aria-expanded", "false");
      const popup = event.popup.getElement();
      if (popup && popup.contains(document.activeElement)) button.focus();
    });
    button.setAttribute("aria-expanded", "false");
    marker.addTo(map);
  }
}

async function draw(root) {
  if (root.dataset.mapDrawn) return;
  root.dataset.mapDrawn = "pending";
  const server = tileServer();
  const found = places(root);
  if (!server || found.length === 0) return;
  let L;
  try {
    L = await leaflet(server.leaflet);
  } catch {
    return; // The list stays: names and links.
  }
  const canvas = canvasIn(root);
  const map = createMap(L, root, canvas, server, reducedMotion());
  drawPopups(L, map, root, canvas, found);
  fit(L, map, root, found);
  root.querySelector(".map__places")?.setAttribute("hidden", "");
  root.classList.add("map--drawn");
  root.dataset.mapDrawn = "true";
}

// ---- a list with its map ---------------------------------------------------

/** The radius of a pin, and of the selected one, in pixels (base.css). */
const PIN = 16;
const SELECTED_PIN = 22;
/** The space kept between two pins moved apart: drawn on whole pixels, two
 * still have 24 by 24 pixel targets clear of each other at any angle. */
const PIN_GAP = 3;

/**
 * Where to draw the pins of `points`, `[{x, y}]` in pixels, so no two
 * overlap: the first (the selected one, larger) on its own place always,
 * each other on its own when that is free, else at the nearest free point.
 *
 * Every pin keeps the next ones' centres out of a circle around it. The
 * nearest free point to a place inside such circles is on the edge of one,
 * straight out from its centre, or where two edges cross; so only those are
 * tried, and a crossing no circle covers always exists.
 */
export function separate(points) {
  const placed = []; // {x, y, reach}
  let crossings = [];
  const free = (at) => placed.every((p) => Math.hypot(p.x - at.x, p.y - at.y) >= p.reach - 1e-6);
  points.forEach((point, index) => {
    let at = point;
    if (index > 0 && !free(point)) {
      let best = Infinity;
      const consider = (x, y, known) => {
        const distance = Math.hypot(x - point.x, y - point.y);
        if (distance >= best || !(known || free({ x, y }))) return;
        best = distance;
        at = { x, y };
      };
      for (const c of crossings) consider(c.x, c.y, true);
      for (const p of placed) {
        const away = Math.hypot(point.x - p.x, point.y - p.y);
        // Two places on one point: to the side.
        const [ux, uy] = away > 0 ? [(point.x - p.x) / away, (point.y - p.y) / away] : [1, 0];
        consider(p.x + ux * p.reach, p.y + uy * p.reach, false);
      }
    }
    const pin = { x: at.x, y: at.y, reach: (index === 0 ? SELECTED_PIN : PIN) + PIN + PIN_GAP };
    crossings = crossings.filter((c) => Math.hypot(pin.x - c.x, pin.y - c.y) >= pin.reach - 1e-6);
    const others = placed.slice();
    placed.push(pin);
    for (const p of others) {
      const apart = Math.hypot(p.x - pin.x, p.y - pin.y);
      if (apart === 0 || apart > pin.reach + p.reach) continue;
      const along = (pin.reach ** 2 - p.reach ** 2 + apart ** 2) / (2 * apart);
      const up = Math.sqrt(Math.max(0, pin.reach ** 2 - along ** 2));
      const [vx, vy] = [(p.x - pin.x) / apart, (p.y - pin.y) / apart];
      for (const side of [up, -up]) {
        const c = { x: pin.x + vx * along - vy * side, y: pin.y + vy * along + vx * side };
        if (free(c)) crossings.push(c);
      }
    }
  });
  return placed.map(({ x, y }) => ({ x, y }));
}

/** Each map tied to a list, by its region. */
const tied = new WeakMap();

/**
 * Tie `root` to the cards of `list`. The map's box and the cards' buttons
 * show at once, so nothing moves when the map is drawn into it later; if
 * Leaflet cannot load they are hidden again and the list is the page.
 */
function tie(root, list) {
  const pins = new Map(); // card -> { place, marker, button }
  let selected = null;
  let L = null;
  let map = null;
  let drawing = null;
  let failed = false;

  const canvas = canvasIn(root);
  const status = document.createElement("p");
  status.className = "map__selected";
  canvas.after(status);

  const show = (visible) => {
    root.hidden = !visible;
    const placed = new Set(places(root).map((p) => p.item));
    for (const card of cardsOf(list)) {
      const button = card.querySelector("[data-map-show]");
      if (button) button.hidden = !visible || !placed.has(card);
    }
  };

  /** The pins drawn apart, the selected one on its place. */
  const spread = () => {
    const order = [...pins.values()].sort((a, b) => (b.place.item === selected) - (a.place.item === selected));
    const points = order.map((pin) => map.latLngToLayerPoint(pin.marker.getLatLng()).round());
    separate(points).forEach((at, i) => {
      const [dx, dy] = [Math.round(at.x - points[i].x), Math.round(at.y - points[i].y)];
      order[i].button.style.transform = dx || dy ? `translate(${dx}px, ${dy}px)` : "";
    });
  };

  const select = (card) => {
    const pin = pins.get(card);
    if (!pin) return;
    if (card !== selected) {
      const before = pins.get(selected);
      before?.button.removeAttribute("aria-current");
      before?.marker.setZIndexOffset(0);
      selected?.removeAttribute("aria-current");
      selected = card;
      card.setAttribute("aria-current", "true");
      pin.button.setAttribute("aria-current", "true");
      pin.marker.setZIndexOffset(1000);
      const { number, name } = pin.place;
      status.textContent = word(root, "labelSelected", "Selected: {name}")
        .replace("{name}", () => (number ? `${number}. ${name}` : name));
    }
    spread();
  };

  const intoView = (element) =>
    element.scrollIntoView({ block: "nearest", behavior: reducedMotion() ? "instant" : "smooth" });

  /** Pins for the cards that have none yet. Returns whether any were added. */
  const addPins = () => {
    let added = false;
    for (const place of places(root)) {
      if (pins.has(place.item)) continue;
      added = true;
      const button = markerButton(place);
      const icon = L.divIcon({ html: button, className: "map__pin map__pin--card", iconSize: [32, 32], iconAnchor: [16, 16] });
      const marker = L.marker([place.lat, place.lon], { icon, keyboard: false, title: "", riseOnHover: true });
      // Leaflet reads Enter as a click of its own; the button's native one is
      // the one kept.
      button.addEventListener("keypress", (event) => {
        if (event.key === "Enter" || event.key === " ") event.stopPropagation();
      });
      // A pin reached by keyboard is moved into the map's view.
      button.addEventListener("focus", () => {
        if (button.matches(":focus-visible")) map.panInside(marker.getLatLng(), { padding: [32, 32], animate: false });
      });
      // Leaflet's click, not the button's: it leaves out the end of a drag.
      marker.on("click", () => {
        select(place.item);
        intoView(place.item);
      });
      marker.addTo(map);
      pins.set(place.item, { place, marker, button });
    }
    return added;
  };

  const drawTied = async () => {
    try {
      const server = tileServer();
      L = await leaflet(server.leaflet);
      root.classList.add("map--drawn");
      map = createMap(L, root, canvas, server, reducedMotion());
    } catch {
      failed = true;
      show(false);
      return false;
    }
    fit(L, map, root, places(root));
    addPins();
    select(places(root)[0].item);
    // After the first selection, so only a change is announced.
    status.setAttribute("role", "status");
    map.on("zoomend", spread);
    root.dataset.mapDrawn = "true";
    return true;
  };

  list.addEventListener("click", async (event) => {
    const button = event.target instanceof Element && event.target.closest("[data-map-show]");
    const card = button && button.closest(CARD);
    if (!card || card.closest(LIST) !== list) return;
    if (!(await controller.draw())) return;
    const pin = pins.get(card);
    if (!pin) return;
    select(card);
    map.panTo(pin.marker.getLatLng(), { animate: !reducedMotion() });
    intoView(root);
  });

  const controller = {
    draw: () => (drawing ??= drawTied()),
    /** The list gained or revealed cards. */
    sync: () => {
      if (failed) return;
      show(true);
      if (!map || !addPins()) return;
      const found = places(root);
      if (!found.every((p) => map.getBounds().contains([p.lat, p.lon]))) fit(L, map, root, found);
      spread();
    },
  };
  show(true);
  return controller;
}

const drawAny = (root) => (tied.has(root) ? tied.get(root).draw() : draw(root));

// Drawn when it comes near the window, not before: a map below the fold
// loads neither Leaflet nor a tile until the visitor scrolls towards it.
const observer =
  "IntersectionObserver" in window
    ? new IntersectionObserver(
        (entries) => {
          for (const entry of entries) {
            if (!entry.isIntersecting) continue;
            observer.unobserve(entry.target);
            drawAny(entry.target);
          }
        },
        { rootMargin: "300px 0px" },
      )
    : null;

/** Watch each map in `roots` that is not drawn or watched yet. */
function watch(roots) {
  for (const root of roots) {
    if (root.dataset.mapWatched) continue;
    const list = listOf(root);
    if (list) {
      // No place on show yet: hidden, until cards that have one arrive.
      if (!tileServer() || places(root).length === 0) continue;
      tied.set(root, tie(root, list));
    }
    root.dataset.mapWatched = "true";
    if (observer) observer.observe(root);
    else drawAny(root);
  }
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", () => watch(document.querySelectorAll(MAP)));
} else {
  watch(document.querySelectorAll(MAP));
}

// Rows a pager appended in place (`load-more.js`) or revealed
// (`show-more.js`) may hold maps of their own, watched as the first page's
// are, and cards that join a list whose map is already here.
function rowsChanged(event) {
  const lists = new Set();
  for (const node of event.detail?.rows ?? []) {
    if (!(node instanceof Element)) continue;
    watch(node.matches(MAP) ? [node] : node.querySelectorAll(MAP));
    const list = node.closest(LIST);
    if (list) lists.add(list);
  }
  for (const list of lists) {
    for (const root of list.querySelectorAll(MAP)) {
      if (listOf(root) !== list) continue;
      if (tied.has(root)) tied.get(root).sync();
      else watch([root]);
    }
  }
}
document.addEventListener("display:rows-added", rowsChanged);
document.addEventListener("display:rows-shown", rowsChanged);
