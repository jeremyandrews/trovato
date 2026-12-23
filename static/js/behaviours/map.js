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

const MAP = '[data-behaviour="map"]';
const MENU = 'details[data-behaviour="open_in_maps"]';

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

/** The places of a map's list that hold a point in range. */
function places(root) {
  return [...root.querySelectorAll(".map__places > .map__place")]
    .map((item) => ({
      item,
      lat: Number.parseFloat(item.dataset.lat),
      lon: Number.parseFloat(item.dataset.lon),
      number: item.dataset.number || "",
      name: (item.querySelector(".map__name")?.textContent || "").trim(),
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
  const reduced = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const canvas = document.createElement("div");
  canvas.className = "map__canvas";
  canvas.setAttribute("role", "group");
  canvas.setAttribute("aria-label", root.getAttribute("aria-label") || tr("Map"));
  root.prepend(canvas);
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

  if (found.length === 1) {
    const zoom = Number.parseInt(root.dataset.zoom, 10);
    map.setView([found[0].lat, found[0].lon], Number.isFinite(zoom) ? Math.min(Math.max(zoom, 1), 19) : 15);
  } else {
    const bounds = L.latLngBounds(found.map((p) => [p.lat, p.lon]));
    // Clear of the zoom buttons (top left) and the attribution (bottom
    // right), so no marker lies under a control.
    map.fitBounds(bounds, { paddingTopLeft: [72, 72], paddingBottomRight: [48, 48], maxZoom: 17 });
  }
  root.querySelector(".map__places")?.setAttribute("hidden", "");
  root.classList.add("map--drawn");
  root.dataset.mapDrawn = "true";
}

// Drawn when it comes near the window, not before: a map below the fold
// loads neither Leaflet nor a tile until the visitor scrolls towards it.
const observer =
  "IntersectionObserver" in window
    ? new IntersectionObserver(
        (entries) => {
          for (const entry of entries) {
            if (!entry.isIntersecting) continue;
            observer.unobserve(entry.target);
            draw(entry.target);
          }
        },
        { rootMargin: "300px 0px" },
      )
    : null;

/** Watch each map in `roots` that is not drawn or watched yet. */
function watch(roots) {
  for (const root of roots) {
    if (root.dataset.mapWatched) continue;
    root.dataset.mapWatched = "true";
    if (observer) observer.observe(root);
    else draw(root);
  }
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", () => watch(document.querySelectorAll(MAP)));
} else {
  watch(document.querySelectorAll(MAP));
}

// Rows a pager appended in place (`load-more.js`) may hold maps of their
// own: watched as the first page's are.
document.addEventListener("display:rows-added", (event) => {
  for (const node of event.detail?.rows ?? []) {
    if (!(node instanceof Element)) continue;
    watch(node.matches(MAP) ? [node] : node.querySelectorAll(MAP));
  }
});
