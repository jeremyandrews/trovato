// WCAG 2.4.7, 2.4.11 and 2.5.8: every control Tab reaches shows its focus,
// is not covered, and is a big enough target (checks.mjs, `focusVisible`).
import { focusVisible } from './checks.mjs';
import { eachView } from './demo.mjs';

eachView(focusVisible, 'focus');
