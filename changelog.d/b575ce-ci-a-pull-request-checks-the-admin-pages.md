A pull request checks the administration's pages in two modes instead of four.
Every one opened each admin page in light, dark, 320 px wide and right to left,
on two runners for about 25 minutes. Now one that changes no stylesheet, none of
these checks and nothing they run on opens every page in light and right to
left, in less time on each runner. Right to left was chosen because it caught
the most breaks that light passed. `main`, the nightly run and every other pull request still
check all four, so a page that scrolls sideways on a narrow screen, or a contrast
that only the dark colors break, can show on `main` first. See
`docs/testing-ci.md`; `docs/admin/accessibility.md` says how to run one mode
before pushing.
