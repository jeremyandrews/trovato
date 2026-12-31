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
// - A marker is a button named for its place. It opens a popup, the place's
//   card, holding its time and its menu, a copy of the list's, open, with the
//   same links. A mouse resting on the marker opens the card, and leaving both
//   closes it; a click, a tap or Enter keeps it open until it is closed
//   (`drawPopups`). The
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
//
// Driving routes (docs/design/display.md, "Driving routes"), on both kinds of
// map: the region may name a start (`data-origin-latitude`,
// `data-origin-longitude`, `data-origin-label`), drawn as a pin of its own,
// and a place a stored route to it (`data-route`, a GeoJSON LineString, with
// `data-route-minutes` and an optional `data-route-distance` in kilometres).
// Pointing at a place or focusing it, on its pin or its card, draws the route
// and says its time; so does a tap, or selecting a card's place. Where a pin
// opens a popup, the route is that of the open one. One route shows at a
// time, and nothing is ever fetched for one (`showRoutes`).

const MAP = '[data-behaviour="map"]';
const MENU = 'details[data-behaviour="open_in_maps"]';
const LIST = "[data-map-list]";
const CARD = "[data-map-card]";

/** `source` in the page's language, its `{name}` placeholders from `args`. */
const tr = (source, args = {}) =>
  typeof window.trovatoText === "function"
    ? window.trovatoText(source, args)
    : source.replace(/\{([a-z_]+)\}/g, (whole, name) => String(args[name] ?? whole));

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
    .filter((p) => inRange(p.lat, p.lon));
}

/** The most points a route may have, as the kernel checks (display/route.rs). */
const MAX_ROUTE_POINTS = 2000;
/** The longest drive, in minutes (a week), and distance, in kilometres. */
const MAX_MINUTES = 7 * 24 * 60;
const MAX_KILOMETRES = 20000;

const inRange = (lat, lon) => Number.isFinite(lat) && Number.isFinite(lon) && Math.abs(lat) <= 90 && Math.abs(lon) <= 180;

/** A drive's time, and its distance when there is one, in words. */
function driveText(minutes, distance) {
  const total = Math.max(1, Math.round(minutes));
  const [hours, rest] = [Math.floor(total / 60), total % 60];
  let time = tr("{minutes} min", { minutes: rest });
  if (hours && rest) time = tr("{hours} h {minutes} min", { hours, minutes: rest });
  else if (hours) time = tr("{hours} h", { hours });
  return distance > 0 && distance <= MAX_KILOMETRES
    ? tr("About {time} by car, {distance} km", { time, distance: Math.max(1, Math.round(distance)) })
    : tr("About {time} by car", { time });
}

/**
 * The route in a place's data, `{points: [[lat, lon]], label}`, or null when
 * it has none that can be drawn. GeoJSON writes a point longitude first.
 */
export function readRoute(data) {
  const minutes = Number(data.routeMinutes);
  if (!data.route || !(minutes > 0 && minutes <= MAX_MINUTES)) return null;
  let line = null;
  try {
    line = JSON.parse(data.route);
  } catch {
    return null;
  }
  const stored = line?.type === "LineString" && Array.isArray(line.coordinates) ? line.coordinates : [];
  if (stored.length < 2 || stored.length > MAX_ROUTE_POINTS) return null;
  if (!stored.every((point) => Array.isArray(point) && inRange(point[1], point[0]))) return null;
  return { points: stored.map(([lon, lat]) => [lat, lon]), label: driveText(minutes, Number(data.routeDistance)) };
}

/** Each place's route, read once, by the element that carries it. */
const routes = new WeakMap();

function routeOf(place) {
  if (!routes.has(place.item)) routes.set(place.item, readRoute(place.item.dataset));
  return routes.get(place.item);
}

/** The start a map names, `[lat, lon]`, or null. */
function startOf(root) {
  const start = [root.dataset.originLatitude, root.dataset.originLongitude].map((n) => Number.parseFloat(n));
  return inRange(...start) ? start : null;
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

/**
 * A pin that listens for a double click keeps it from the map, which would
 * zoom: a second quick tap on a pin only hides what the first showed.
 */
const keepDoubleTap = () => {};

/** A popup's content: the place's driving time, and its menu, open, or its name alone. */
function popupContent(L, place) {
  const content = document.createElement("div");
  content.className = "map__popup";
  // The list that says the time is hidden once the map is drawn.
  const time = place.item.querySelector(".map__time");
  if (time) content.append(time.cloneNode(true));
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

/** Clear of the zoom buttons (top left) and the attribution (bottom right). */
const CLEAR = { paddingTopLeft: [72, 72], paddingBottomRight: [48, 48] };

/**
 * The map moved to show all of `found`, or its one place. When any has a
 * route, all the routes and the start too, so showing one moves nothing.
 */
function fit(L, map, root, found) {
  const drives = found.map(routeOf).filter(Boolean);
  if (found.length === 1 && drives.length === 0) {
    const zoom = Number.parseInt(root.dataset.zoom, 10);
    map.setView([found[0].lat, found[0].lon], Number.isFinite(zoom) ? Math.min(Math.max(zoom, 1), 19) : 15);
  } else {
    const bounds = L.latLngBounds(found.map((p) => [p.lat, p.lon]));
    for (const { points } of drives) for (const point of points) bounds.extend(point);
    const start = startOf(root);
    if (drives.length > 0 && start) bounds.extend(start);
    map.fitBounds(bounds, { ...CLEAR, maxZoom: 17 });
  }
}

/** How far the pointer may drift, in pixels, and still count as at rest. */
const AT_REST = 24;
/** How far it may, once a map moved a pin out from under it, before it counts
 * as having left that pin. */
const LEAVING = 8;

/** How long the mouse rests on a pin before its popup opens, and how long the
 * popup stays once the mouse has left both, in milliseconds. */
const OPEN_AFTER = 100;
const CLOSE_AFTER = 300;

/** What in a card or popup takes a tap for itself. */
const CONTROLS = "a, button, summary, input, select, textarea, label";

/**
 * The start's pin and the places' routes on one map. `scope` holds the map
 * and whatever else stands for its places (a list's cards): the caller says
 * which element is whose with `own(element, place)`.
 *
 * The route shown is that of the place pointed at or focused, whichever came
 * last, else of the one chosen: tapped, its popup open, or selected on a list's
 * map. So a place chosen with a click never keeps the next one pointed at from
 * showing. `tapped` is told of a tap on an element of `scope` off the map.
 *
 * Where a pin opens a popup, `popups` is told what the mouse points at
 * (`pointed(place)`), what the keyboard focuses (`focused(place, element)`)
 * and to close everything (`dismiss()`, true when a popup was open); while it
 * moves focus itself (`busy()`) the focus says nothing of the visitor. The
 * open popup's place stands for the one pointed at: route and popup are of
 * one place.
 */
function showRoutes(L, map, root, canvas, scope, { tapped = () => {}, popups = null } = {}) {
  const start = startOf(root);
  if (start) {
    const name = (root.dataset.originLabel || "").trim();
    const mark = document.createElement("span");
    mark.className = "map__start";
    mark.setAttribute("role", "img");
    mark.setAttribute("aria-label", name ? tr("Start: {name}", { name }) : tr("Start"));
    const icon = L.divIcon({ html: mark, className: "map__pin", iconSize: [28, 28], iconAnchor: [14, 14] });
    // Under the places' pins, which take taps.
    L.marker(start, { icon, keyboard: false, interactive: false, zIndexOffset: -10000 }).addTo(map);
  }

  const label = document.createElement("p");
  label.className = "map__route";
  label.setAttribute("role", "status");
  canvas.append(label);
  const drawing = L.layerGroup().addTo(map);

  const owners = new WeakMap(); // element -> place
  let pointed = null;
  let focused = null;
  let chosen = null;
  let focusLast = false;
  let shown = null;
  let opened = null; // the place whose popup is open
  // How the click now arriving began. Read at `pointerdown`: WebKit says the
  // click after a tap came from a mouse.
  let began = "";
  let pointer = { x: 0, y: 0 };
  // Where the pointer was when the map moved under it, or a finger touched:
  // until it leaves there, what now lies under it was not pointed at.
  let rest = null;
  let over = false; // since `rest`, the mouse was on the open popup or its pin
  let zooming = false;
  let waiting = false;
  let moving = false;

  const tapping = () => began === "touch" || began === "pen";

  const placeAt = (target) => {
    for (let at = target; at instanceof Element; at = at.parentElement) {
      if (owners.has(at)) return owners.get(at);
      if (at === scope) break;
    }
    return null;
  };

  /** What comes under the mouse where it is now was not pointed at. */
  const settleMouse = () => {
    rest = pointer;
    over = false;
  };

  /**
   * The mouse moved, but not far enough from `rest` to point at anything new.
   * It can still leave the open popup and its pin, or come back to them.
   */
  const near = (event) => {
    if (!popups || !opened || tapping() || event.buttons) return;
    const place = placeAt(event.target);
    if (place === opened) over = true;
    else if (over) over = false;
    else if (place || Math.hypot(pointer.x - rest.x, pointer.y - rest.y) < LEAVING) return;
    const next = place === opened ? place : null;
    if (next === pointed) return;
    pointed = next;
    popups.pointed(next);
  };

  /** The map moved to hold the whole route, only when it does not. */
  const makeRoom = () => {
    if (!shown) return;
    if (zooming) {
      waiting = true; // Leaflet drops a move asked for during a zoom.
      return;
    }
    const { points } = routeOf(shown);
    const size = map.getSize();
    const fits = points.every((point) => {
      const { x, y } = map.latLngToContainerPoint(point);
      return x >= 0 && y >= 0 && x <= size.x && y <= size.y;
    });
    if (fits) return;
    settleMouse();
    map.fitBounds(L.latLngBounds(points), { ...CLEAR, maxZoom: map.getZoom(), animate: !reducedMotion() });
  };
  map.on("movestart", () => (moving = true));
  map.on("moveend", () => (moving = false));
  map.on("zoomstart", () => (zooming = true));
  map.on("zoomend", () => {
    zooming = false;
    if (!waiting) return;
    waiting = false;
    makeRoom();
  });

  const update = () => {
    const mouse = popups ? opened : pointed;
    const current = (focusLast ? focused || mouse : mouse || focused) || chosen;
    const next = current && routeOf(current) ? current : null;
    // An open popup says its place's time itself: the label, which would lie
    // over the popup's corner, is then for screen readers alone.
    label.classList.toggle("visually-hidden", next !== null && next === opened);
    if (next === shown) return;
    shown = next;
    drawing.clearLayers();
    label.textContent = next ? routeOf(next).label : "";
    if (!next) return;
    for (const [className, weight] of [["map__line-edge", 9], ["map__line", 5]]) {
      const line = L.polyline(routeOf(next).points, { className, weight, opacity: 1, interactive: false, noClip: true });
      line.addTo(drawing);
      // The whole length as 1, for the stylesheet to draw it in.
      line.getElement()?.setAttribute("pathLength", "1");
    }
    makeRoom();
  };

  const choose = (place) => {
    chosen = place;
    if (tapping()) pointed = focused = null;
    update();
  };
  const toggle = (place) => choose(chosen === place ? null : place);

  scope.addEventListener("pointerdown", (event) => {
    began = event.pointerType;
    pointer = { x: event.clientX, y: event.clientY };
    if (tapping()) rest = pointer;
  }, true);
  scope.addEventListener("pointermove", (event) => {
    if (event.pointerType !== "mouse") return;
    pointer = { x: event.clientX, y: event.clientY };
    if (rest && Math.hypot(pointer.x - rest.x, pointer.y - rest.y) < AT_REST) {
      near(event);
      return;
    }
    rest = null;
    // A mouse in use after a finger.
    if (tapping()) began = "mouse";
    // A map being dragged passes under the mouse: no pin is pointed at.
    if (popups && event.buttons) return;
    const place = placeAt(event.target);
    if (place === pointed) return;
    pointed = place;
    focusLast = false;
    popups?.pointed(place);
    update();
  }, { passive: true });
  scope.addEventListener("pointerleave", (event) => {
    if (event.pointerType !== "mouse") return;
    pointed = null;
    if (popups) rest = null; // Wherever it comes back, it is pointing anew.
    popups?.pointed(null);
    update();
  });
  scope.addEventListener("focusin", (event) => {
    if (popups?.busy()) return;
    focused = event.target.matches(":focus-visible") ? placeAt(event.target) : null;
    focusLast = focused !== null;
    if (focused) popups?.focused(focused, event.target);
    update();
  });
  scope.addEventListener("focusout", (event) => {
    if (event.relatedTarget instanceof Node && scope.contains(event.relatedTarget)) return;
    focused = null;
    update();
  });
  scope.addEventListener("click", (event) => {
    if (!tapping() || canvas.contains(event.target) || event.target.closest(CONTROLS)) return;
    const place = placeAt(event.target);
    if (place) tapped(place);
  });
  document.addEventListener("keydown", (event) => {
    began = "key";
    if (event.key !== "Escape") return;
    if (popups) {
      // The pin still under the mouse stays the one pointed at, so its popup
      // does not open again until the mouse has left it.
      popups.dismiss();
      focused = null;
    } else {
      if (!shown) return;
      rest = pointer;
      pointed = focused = chosen = null;
    }
    update();
  });
  map.on("click", () => choose(null));

  return {
    own: (element, place) => owners.set(element, place),
    tapping,
    choose,
    toggle,
    byKeyboard: () => began === "key",
    /** The map moved by `offset` pixels, what comes under the mouse then not
     * pointed at. */
    move: (offset) => {
      settleMouse();
      map.panBy(offset, { animate: !reducedMotion() });
    },
    /** The shown route's box in the map, its line's width included, or null. */
    routeBox: () => {
      if (!shown) return null;
      const box = L.bounds(routeOf(shown).points.map((point) => map.latLngToContainerPoint(point)));
      return { left: box.min.x - 5, right: box.max.x + 5, top: box.min.y - 5, bottom: box.max.y + 5 };
    },
    /** `then`, once the map is still. Leaflet starts a zoom a frame late. */
    whenStill: (then) => {
      const look = () => window.requestAnimationFrame(() => (moving ? map.once("moveend", look) : then()));
      look();
    },
    /** The popup of `place` opened: all of it stands for the place. */
    open: (place, popup) => {
      owners.set(popup, place);
      opened = place;
      if (tapping()) pointed = focused = null;
      update();
    },
    /** That popup closed. */
    close: (place, popup) => {
      owners.delete(popup);
      if (opened === place) opened = null;
      if (tapping()) pointed = focused = null;
      // What lay under the popup, and so under the mouse, was not pointed at.
      if (pointed && placeAt(document.elementFromPoint(pointer.x, pointer.y)) !== pointed) {
        pointed = null;
        settleMouse();
      }
      update();
    },
  };
}

/**
 * How far to move a map `size` pixels long, along one axis, for all of `card`
 * (its start and end) to be in it, `margin` from the edge. The margin gives
 * way before the route does: one wholly on show stays so when both fit.
 * `routeSpan` answers with the route's start and end, or null, and is asked
 * only when the card does not fit: a route may have 2,000 points.
 */
export function moveFor([start, end], size, margin, routeSpan) {
  if (start >= margin && end <= size - margin) return 0;
  const route = routeSpan();
  const back = start < margin;
  const wanted = back ? start - margin : end - size + margin;
  const least = back ? Math.min(0, start) : Math.max(0, end - size);
  if (!route || route[0] < 0 || route[1] > size) return Math.round(wanted);
  const kept = back ? Math.max(wanted, route[1] - size) : Math.min(wanted, route[0]);
  return Math.round(back ? Math.min(least, kept) : Math.max(least, kept));
}

/**
 * A marker for each place, opening a popup with the place's menu: its card.
 *
 * Two places at most have a claim to the one popup on show: the `kept` one,
 * clicked, tapped or opened from the keyboard, and the `passing` one, which
 * the mouse rests on or in, and which goes first. The mouse gone, the kept
 * one's popup is back. The popups are the module's to open and close, not
 * bound to their markers: Leaflet's own click on a marker would close the
 * popup that pointing had just opened.
 */
function drawPopups(L, map, root, canvas, found) {
  const close = word(root, "labelClose", "Close");
  const cards = new Map(); // place -> { popup, button, settle }
  let kept = null;
  let passing = null;
  let shown = null;
  let fading = null; // the element of the last popup closed, on its way out
  let changing = false; // a popup opens or closes because `show` says so
  // Where the keyboard was in the kept popup when a passing one replaced it.
  let left = null; // { place, element }
  let opening = 0;
  let closing = 0;

  const stay = () => {
    window.clearTimeout(opening);
    window.clearTimeout(closing);
    opening = closing = 0;
  };

  /**
   * The popup of the passing place, else of the kept one, else none. Focus in
   * a popup that goes waits on its marker, and is back where it was when a
   * passing popup gives way to the kept one again. `settled`: not when the
   * caller measures the popup itself.
   */
  const show = (settled = true) => {
    const next = passing || kept;
    if (next === shown) return;
    changing = true;
    const inside = document.activeElement;
    if (shown && cards.get(shown).popup.getElement().contains(inside)) {
      if (passing && shown === kept) left = { place: shown, element: inside };
      cards.get(shown).button.focus({ preventScroll: true });
    }
    if (next) {
      cards.get(next).popup.openOn(map);
      if (settled) cards.get(next).settle();
    } else {
      cards.get(shown).popup.close();
    }
    if (left && next === left.place) {
      if (document.activeElement === cards.get(next).button) left.element.focus({ preventScroll: true });
      left = null;
    }
    changing = false;
  };

  /** Neither place has a claim any more. Returns whether a popup was open. */
  const dismiss = () => {
    stay();
    const open = shown !== null;
    kept = passing = left = null;
    show();
    return open;
  };

  /** `place`'s popup stays until it is closed. */
  const keep = (place, settled) => {
    stay();
    if (left?.place !== place) left = null;
    kept = place;
    passing = null;
    show(settled);
  };

  const drives = showRoutes(L, map, root, canvas, root, {
    popups: {
      pointed: (place) => {
        window.clearTimeout(opening);
        if (place && place === shown) {
          stay();
          return;
        }
        if (passing && !closing) {
          closing = window.setTimeout(() => {
            closing = 0;
            passing = null;
            show();
          }, CLOSE_AFTER);
        }
        if (!place) return;
        opening = window.setTimeout(() => {
          stay();
          passing = place === kept ? null : place;
          show();
        }, OPEN_AFTER);
      },
      focused: (place, element) => {
        // The keyboard inside a popup keeps it; on another pin it goes first.
        if (passing && place === passing) {
          if (cards.get(place).popup.getElement()?.contains(element)) keep(place);
        } else if (passing) {
          stay();
          passing = null;
          show();
        }
      },
      dismiss,
      busy: () => changing,
    },
  });
  map.on("click", dismiss);
  map.on("dragstart", () => window.clearTimeout(opening));

  for (const place of found) {
    const button = markerButton(place);
    drives.own(button, place);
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
      return content;
    };
    marker.on("dblclick", keepDoubleTap);
    // A popup that says a driving time leaves its pin in sight below it, clear
    // of the credit in the corner: the pin is where the route ends.
    const timed = place.item.querySelector(".map__time") !== null;
    const popup = L.popup({ maxWidth: 300, autoPan: false }, marker)
      .setLatLng(marker.getLatLng())
      .setContent(popupFor);
    // Escape in the popup, its close button included, closes it and puts
    // focus back on its marker.
    const escape = (key) => {
      if (key.key !== "Escape") return;
      popup.close();
      button.focus();
    };

    /** The map moved no further than it takes to have the whole popup in it. */
    const makeRoom = () => {
      if (shown !== place) return;
      const [card, box] = [popup.getElement().getBoundingClientRect(), canvas.getBoundingClientRect()];
      const tip = Number.parseFloat(window.getComputedStyle(popup.getElement()).marginBottom);
      const span = (from, to) => () => {
        const route = drives.routeBox();
        return route && [route[from], route[to]];
      };
      const x = moveFor([card.left - box.left, card.right - box.left], box.width, 16, span("left", "right"));
      const y = moveFor([card.top - box.top, card.bottom + tip - box.top], box.height, timed ? 8 : 16, span("top", "bottom"));
      if (x || y) drives.move([x, y]);
    };

    /**
     * The popup's menu opened, and the popup measured again for it: no wider
     * or taller than the map, scrolling inside when it must, and moved into
     * view once the map has shown the route.
     */
    const settle = () => {
      const copy = popupFor().querySelector(MENU);
      if (copy) copy.open = true;
      const credit = map.attributionControl?.getContainer()?.offsetHeight || 0;
      popup.options.maxWidth = Math.min(300, canvas.clientWidth - 80);
      popup.options.maxHeight = Math.max(96, canvas.clientHeight - (timed ? 78 + credit : 64));
      if (popup.isOpen()) popup.update();
      drives.whenStill(makeRoom);
    };
    cards.set(place, { popup, button, settle });

    // Leaflet's click, not the button's: it leaves out the end of a drag.
    marker.on("click", () => {
      if (kept === place && shown === place) {
        dismiss();
        return;
      }
      const keyboard = drives.byKeyboard();
      keep(place, false);
      // After the click has reached the document, where the maps menu module
      // closes every open menu outside the one clicked. Opened from the
      // keyboard, the popup takes focus.
      window.setTimeout(() => {
        if (shown !== place) return;
        settle();
        if (keyboard) (popupFor().querySelector(".look-maps__links a[href]") || popupFor().querySelector("summary"))?.focus();
      }, 0);
    });
    // Leaflet reads Enter on a marker as a click of its own; the button's
    // native click follows, and is the one kept.
    button.addEventListener("keypress", (event) => {
      if (event.key === "Enter" || event.key === " ") event.stopPropagation();
    });
    marker.on("popupopen", () => {
      shown = place;
      button.setAttribute("aria-expanded", "true");
      const element = popup.getElement();
      // The one before is gone at once, not faded out: never two on show.
      if (fading) fading.style.visibility = "hidden";
      fading = null;
      element.style.pointerEvents = element.style.visibility = "";
      // The place's route stays as long as its popup.
      drives.open(place, element);
      element.addEventListener("keydown", escape);
      const closeButton = element.querySelector(".leaflet-popup-close-button");
      if (closeButton) {
        closeButton.setAttribute("aria-label", close);
        closeButton.title = close;
      }
    });
    marker.on("popupclose", () => {
      shown = null;
      button.setAttribute("aria-expanded", "false");
      const element = popup.getElement();
      // It fades out where it was, and is not pointed at any more.
      element.style.pointerEvents = "none";
      fading = element;
      drives.close(place, element);
      if (element.contains(document.activeElement)) button.focus();
      // Closed with its button, or by a click elsewhere on the map. A kept
      // popup that this one stood before is back once the mouse has left.
      if (changing) return;
      stay();
      if (passing) {
        passing = null;
        closing = window.setTimeout(() => {
          closing = 0;
          show();
        }, CLOSE_AFTER);
      } else {
        kept = null;
      }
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
  fit(L, map, root, found);
  drawPopups(L, map, root, canvas, found);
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
  let drives = null;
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

  /**
   * The card of a chosen pin brought into view, unless the list is under the
   * map (a phone) and that would scroll the place's route away.
   */
  const cardIntoView = (place) => {
    const [above, below] = [root.getBoundingClientRect(), place.item.getBoundingClientRect()];
    const stacked = above.left < below.right && below.left < above.right;
    if (!(stacked && routeOf(place))) intoView(place.item);
  };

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
        if (drives.tapping()) drives.toggle(place);
        else drives.choose(place);
        cardIntoView(place);
      });
      drives.own(button, place);
      drives.own(place.item, place);
      marker.on("dblclick", keepDoubleTap);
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
    drives = showRoutes(L, map, root, canvas, list, {
      tapped: (place) => {
        select(place.item);
        drives.toggle(place);
      },
    });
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
    drives.choose(pin.place);
    // A route is shown whole, its place with it; without one the pin is centred.
    if (!routeOf(pin.place)) map.panTo(pin.marker.getLatLng(), { animate: !reducedMotion() });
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
