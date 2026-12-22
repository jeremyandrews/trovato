// WCAG 1.4.10 at 320 by 256 CSS pixels (checks.mjs, `reflows`).
import { reflows } from './checks.mjs';
import { open, pages, palettes, test, useSettings } from './demo.mjs';

// The theme's last palette, whichever checks ran before these.
test.beforeAll(async () => {
  await useSettings({ palette: palettes.at(-1) });
});

for (const [name, address, shows] of pages) {
  test(`${name} reflows at 320 by 256`, async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 256 });
    await open(page, address, shows);
    await reflows(page);
  });
}
