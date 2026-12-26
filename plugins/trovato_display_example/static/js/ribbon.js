// The `ribbon` spread's module (trovato_display_example): Left and Right
// scroll the ribbon one row while it has the focus. Attached once, only on a
// page that draws a ribbon, as <script type="module" src>; it loads nothing
// from anywhere else. Without it the ribbon still scrolls.
for (const list of document.querySelectorAll("[data-ribbon] .spread-ribbon__items")) {
  list.addEventListener("keydown", (event) => {
    if (event.target !== list || (event.key !== "ArrowLeft" && event.key !== "ArrowRight")) {
      return;
    }
    const first = list.querySelector(".spread-ribbon__item");
    if (!first) {
      return;
    }
    const step = first.getBoundingClientRect().width;
    const rtl = getComputedStyle(list).direction === "rtl";
    const forward = (event.key === "ArrowRight") !== rtl;
    list.scrollBy({ left: forward ? step : -step });
    event.preventDefault();
  });
}
