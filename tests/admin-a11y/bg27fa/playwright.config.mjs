// The demo blogs' comment threads (BG27fa), run by hand against a server
// seeded with `trovato generate --demo themes` and started with
// TENANT_RESOLUTION_METHOD=host: `npx playwright test -c bg27fa`.
// DEMO_PORT is the server's port (default 3000); every <name>.demo.test
// resolves to this machine.
import { defineConfig, devices } from '@playwright/test';

export default defineConfig({
  testDir: '.',
  workers: 1,
  timeout: 60_000,
  reporter: [['list']],
  use: {
    ...devices['Desktop Chrome'],
    launchOptions: { args: ['--host-resolver-rules=MAP *.demo.test 127.0.0.1'] },
  },
});
