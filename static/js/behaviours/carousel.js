// Kernel behaviour `carousel` (docs/design/display.md, section 2): a
// scrolling list of slides marked [data-behaviour="carousel"] gains previous
// and next buttons and a position count. Without this module it is a list
// that scrolls sideways. With `data-loop` next and previous wrap around;
// without it they stop at the ends.
for (const carousel of document.querySelectorAll('[data-behaviour="carousel"]')) {
  const track = carousel.querySelector(".look-carousel__slides");
  const slides = track ? [...track.children] : [];
  if (slides.length < 2) continue;
  const loop = carousel.dataset.loop === "true";
  let index = 0;
  const controls = document.createElement("div");
  controls.className = "look-carousel__controls";
  const previous = document.createElement("button");
  previous.type = "button";
  previous.textContent = "‹";
  previous.setAttribute("aria-label", "Previous");
  const status = document.createElement("span");
  status.className = "look-carousel__status";
  status.setAttribute("aria-live", "polite");
  const following = document.createElement("button");
  following.type = "button";
  following.textContent = "›";
  following.setAttribute("aria-label", "Next");
  controls.append(previous, status, following);
  carousel.append(controls);
  const show = (to) => {
    index = loop ? (to + slides.length) % slides.length : Math.max(0, Math.min(slides.length - 1, to));
    track.scrollTo({ left: slides[index].offsetLeft - track.offsetLeft, behavior: "smooth" });
    status.textContent = `${index + 1} / ${slides.length}`;
    previous.disabled = !loop && index === 0;
    following.disabled = !loop && index === slides.length - 1;
  };
  previous.addEventListener("click", () => show(index - 1));
  following.addEventListener("click", () => show(index + 1));
  show(0);
}
