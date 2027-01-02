// Groups the digits of each live counter the way the page's language writes
// them. The page reads the same without it.
const language = document.documentElement.lang || undefined;
for (const value of document.querySelectorAll(".live-counter__value")) {
  const number = Number(value.textContent);
  if (Number.isFinite(number)) {
    value.textContent = new Intl.NumberFormat(language).format(number);
  }
}
