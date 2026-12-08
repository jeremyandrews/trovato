// Kernel behaviour `lightbox` (docs/design/display.md, section 2): an image
// link marked [data-behaviour="lightbox"] opens its image in a modal dialog.
// Without this module the link opens the image itself.
const dialog = document.createElement("dialog");
dialog.className = "lightbox";
const close = document.createElement("button");
close.type = "button";
close.className = "lightbox__close";
close.textContent = "×";
close.setAttribute("aria-label", "Close");
const image = document.createElement("img");
image.className = "lightbox__image";
dialog.append(close, image);
close.addEventListener("click", () => dialog.close());
dialog.addEventListener("click", (event) => {
  if (event.target === dialog) dialog.close();
});
document.body.append(dialog);

for (const link of document.querySelectorAll('[data-behaviour="lightbox"]')) {
  link.addEventListener("click", (event) => {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey) return;
    event.preventDefault();
    image.src = link.getAttribute("href");
    image.alt = link.querySelector("img")?.alt ?? "";
    dialog.showModal();
    close.focus();
  });
}
