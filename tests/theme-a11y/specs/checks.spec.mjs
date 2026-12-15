// The checks themselves, on pages written to fail them: each faulty page
// fails its check with the fault named, and the same page put right passes,
// so the failure is that fault and nothing else.
import { expect, test } from '@playwright/test';
import { expectEdged, expectMarked, focusVisible } from './checks.mjs';

const STYLE = `<style>
  :focus-visible { outline: 3px solid #000; outline-offset: 2px; }
  button { min-width: 48px; min-height: 48px; }
</style>`;
const TRAP = `<button id="one">One</button><button id="two">Two</button><button id="three">Three</button>`;
const LINKS = (style) =>
  `<nav><a href="#a" style="${style}">Home</a> · <a href="#b" style="${style}">About</a></nav>`;
const MENU = (current) => `<nav><ul>
  <li><a href="#a" style="font-weight: 700">Home</a></li>
  <li><a href="#b" aria-current="page" style="${current}">Blog</a></li>
  <li><a href="#c">Media</a></li>
</ul></nav>`;

const cases = [
  [
    'a keyboard trap leaves a control unreached',
    focusVisible,
    `${TRAP}<script>
      two.addEventListener('keydown', (e) => { if (e.key === 'Tab') { e.preventDefault(); one.focus(); } });
    </script>`,
    TRAP,
    /Three\W+#\d+: never reached by Tab/,
  ],
  [
    'a small link outside running text is a small target',
    focusVisible,
    LINKS('font-size: 12px; line-height: 1'),
    LINKS('display: inline-block; min-height: 24px; min-width: 24px'),
    /Home\W+#\d+: target/,
  ],
  [
    'an inline block link in running text needs its underline',
    expectMarked,
    '<p>Words before <a href="#a" style="display: inline-block; text-decoration: none">a link</a> and after.</p>',
    '<p>Words before <a href="#a" style="display: inline-block">a link</a> and after.</p>',
    /a link\W+#\d+/,
  ],
  [
    'a current link shown by colour alone is unmarked against any link of its menu',
    expectMarked,
    MENU('color: red'),
    MENU('border-bottom: 2px solid'),
    /Blog\W+#\d+: current, like a\W+Media/,
  ],
  [
    'a control disabled in the page is compared with itself enabled',
    expectMarked,
    '<style>button:disabled { color: #999; }</style><button disabled>Go</button>',
    '<style>button:disabled { color: #999; outline: 1px dashed; }</style><button disabled>Go</button>',
    /Go\W+#\d+: disabled/,
  ],
  [
    "a kernel checkbox the theme stopped the browser drawing is not the system's own",
    async (page) => {
      await page.emulateMedia({ forcedColors: 'active' });
      await expectEdged(page);
    },
    '<input type="checkbox" class="form-checkbox" style="appearance: none; border: 1px solid">',
    '<input type="checkbox" class="form-checkbox">',
    /input\.form-checkbox\W+#\d+/,
  ],
];

for (const [behaviour, check, faulty, right, fault] of cases) {
  test(behaviour, async ({ page }) => {
    await page.setContent(`${STYLE}${faulty}`);
    await expect(check(page)).rejects.toThrow(fault);
    await page.setContent(`${STYLE}${right}`);
    await check(page);
  });
}
