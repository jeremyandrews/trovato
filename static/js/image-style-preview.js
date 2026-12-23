// The image style editor's live preview (B478h): the newest image on the site
// through the effects as the form holds them, before they are saved. The
// preview route makes it on each request and stores nothing; the form posts
// as it always did, so the page works the same without this script.
(function () {
  'use strict';

  const panel = document.querySelector('.image-style-preview[data-preview-base]');
  const image = document.getElementById('image-style-live');
  const status = document.getElementById('image-style-live-status');
  const form = document.getElementById('image_style_form');
  if (!panel || !image || !form) {
    return;
  }
  const base = panel.getAttribute('data-preview-base');
  // The form draws four effect slots, and one more for each further effect
  // a stored style has (`MAX_EFFECTS` in routes/admin_image_style.rs).
  const MAX_SLOTS = 16;

  // The effect chain as the server reads it (`read_style`): a slot with no
  // effect is skipped, desaturate has no size, and the output format is set
  // on the last effect.
  function effects() {
    const value = (name) => {
      const field = form.elements.namedItem(name);
      return field ? String(field.value || '').trim() : '';
    };
    const size = (text) => {
      const n = Number.parseInt(text, 10);
      return Number.isFinite(n) && n >= 1 && n <= 4096 ? n : null;
    };
    const chain = [];
    for (let n = 1; n <= MAX_SLOTS && form.elements.namedItem(`effect_${n}_type`); n += 1) {
      const type = value(`effect_${n}_type`);
      if (!type) {
        continue;
      }
      const sized = type !== 'desaturate';
      chain.push({
        type,
        width: sized ? size(value(`effect_${n}_width`)) : null,
        height: sized ? size(value(`effect_${n}_height`)) : null,
        output_format: null,
      });
    }
    const format = value('output_format');
    if (format && chain.length > 0) {
      chain[chain.length - 1].output_format = format;
    }
    return chain;
  }

  let timer = null;
  let shown = '';
  function refresh() {
    const chain = effects();
    if (chain.length === 0) {
      // Nothing to draw; forgotten, so the same chain restored draws again.
      image.hidden = true;
      shown = '';
      return;
    }
    const url = `${base}?effects=${encodeURIComponent(JSON.stringify(chain))}`;
    if (url === shown) {
      return;
    }
    shown = url;
    if (status) {
      status.textContent = '';
    }
    image.src = url;
  }
  image.addEventListener('load', () => {
    image.hidden = false;
  });
  image.addEventListener('error', () => {
    image.hidden = true;
    if (status) {
      status.textContent = panel.getAttribute('data-error') || '';
    }
  });
  form.addEventListener('input', () => {
    window.clearTimeout(timer);
    timer = window.setTimeout(refresh, 400);
  });
  form.addEventListener('change', refresh);
  refresh();
}());
