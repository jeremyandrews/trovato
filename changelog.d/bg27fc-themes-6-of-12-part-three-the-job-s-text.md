The theme accessibility job checks text spacing, focus, forced colours, reduced motion and large print.

For every palette of each theme it checks, in light and dark, the job now
also applies the WCAG text spacing values and fails on text newly clipped or
boxes newly overlapping; tabs through every control and fails on one Tab
never reaches, a focus indicator smaller than a 2px perimeter, a focused
control something covers, or a target under 24 by 24; repeats the focus walk
with forced colours and fails on a button or field left with no edge; fails
on any transition or animation over 0.01s when the reader asks for reduced
motion; reruns reflow and text spacing at the largest text size and 160%
zoom; and fails on a link in running text with no underline, or a current,
disabled, selected or invalid state shown by colour alone. On Foglio it also
sweeps the theme options one at a time through axe, reflow and text spacing:
each font as the heading and as the body face, each line length, density,
scheme and palette, both ends of the text size and four accent hues.

What it found is fixed in the kernel, for every theme. The kernel's focus
ring is 3px (stock keeps its own 2px), since 2px round a rounded button fell
short, and Tab leaves room for the whole ring on screen. A disabled control
shows a dashed inner outline. Under forced colours every button keeps an
edge. Asked for reduced motion, the kernel's transitions and animations last
at most 0.01s and run once. The login page's "Forgot password?" link and
Foglio's site name are 24px targets. The theme demo's deep thread post now
has a link in its text.
