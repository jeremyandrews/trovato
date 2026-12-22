// The Theme accessibility job (docs/design/themes.md, "The `Theme
// accessibility` CI job"): one theme a run, THEME, against a server seeded by
// scripts/seed-site.sh and listening on THEME_A11Y_PORT (default 3000). Every
// <name>.demo.test resolves to this machine. One worker: the palette specs
// switch the sites' settings with `trovato theme set` between groups, so two
// workers on one server would overwrite each other's. To run side by side, the
// job splits a theme into parts, each with a server of its own
// (scripts/parts.mjs).
import { defineConfig, devices } from '@playwright/test';

export default defineConfig({
  testDir: 'specs',
  workers: 1,
  // A page whose checks take longer than this fails.
  timeout: 30_000,
  reporter: [['list'], ['json', { outputFile: 'test-results/results.json' }]],
  outputDir: 'test-results/output',
  use: {
    ...devices['Desktop Chrome'],
    launchOptions: {
      args: [
        '--host-resolver-rules=MAP *.demo.test 127.0.0.1',
        // Draw a frame when one is asked for, not at the next sixtieth of a
        // second: the focus check waits for four of them at every tab stop.
        '--disable-frame-rate-limit',
      ],
    },
  },
});
