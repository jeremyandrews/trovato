// WCAG 1.4.12: the text spacing sheet clips no text and overlaps no boxes
// (checks.mjs, `keepsTextSpacing`).
import { keepsTextSpacing } from './checks.mjs';
import { eachView, test } from './demo.mjs';

test.use({ bypassCSP: true });

eachView(keepsTextSpacing, 'text spacing');
