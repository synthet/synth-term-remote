// The Mobile group from docs/reports/remote-control-verification-2026-11-05.md, on an emulated phone.
// Chromium only: WebKit is not installed.
const { devices } = require("@playwright/test");
const { test, expect, openTerminal } = require("./harness");

// The browser stays the configured Chromium; the rest of the profile sets a phone viewport, touch
// and a mobile user agent.
const { defaultBrowserType, ...phone } = devices["Pixel 7"];
test.use(phone);

function hasNoSidewaysScroll(page) {
  return page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth);
}

test("the key bar and command bar are inside the phone viewport", async ({ signedIn: page, server, share }) => {
  const terminal = await share();
  await openTerminal(page, server, terminal);
  await expect(page.locator("#keybar")).toBeInViewport({ ratio: 1 });
  await expect(page.locator("#command-input")).toBeInViewport({ ratio: 1 });
});

test("the dashboard and terminal do not scroll sideways on a phone", async ({ signedIn: page, server, share }) => {
  const terminal = await share("--pwd", `/home/user/${"nested/".repeat(20)}project`, "--output", "x".repeat(300));
  await page.goto(server.url);
  await expect(page.locator("#session-list .session-card")).toHaveCount(1);
  expect(await hasNoSidewaysScroll(page)).toBe(true);

  await openTerminal(page, server, terminal);
  await expect(page.locator(".xterm-rows")).toContainText("xxxxxxxx");
  expect(await hasNoSidewaysScroll(page)).toBe(true);
});

test("the sharer receives the phone's terminal size", async ({ signedIn: page, server, share }) => {
  const terminal = await share();
  await openTerminal(page, server, terminal);
  await expect.poll(() => terminal.sizes.length).toBeGreaterThan(0);
  // The share starts at 80x24; a phone fits fewer columns.
  const { rows, cols } = terminal.sizes.at(-1);
  expect(cols).toBeGreaterThan(10);
  expect(cols).toBeLessThan(80);
  expect(rows).toBeGreaterThan(5);
});

test("the manifest and service worker load and the worker registers", async ({ signedIn: page, server }) => {
  const manifest = await page.request.get(`${server.url}/manifest.webmanifest`);
  expect(manifest.status()).toBe(200);
  expect((await manifest.json()).start_url).toBeTruthy();
  const worker = await page.request.get(`${server.url}/sw.js`);
  expect(worker.status()).toBe(200);

  // 127.0.0.1 is a secure context, so the app registers its worker there.
  await expect
    .poll(() =>
      page.evaluate(async () => {
        const registration = await navigator.serviceWorker.getRegistration();
        return registration ? new URL(registration.scope).pathname : null;
      }),
    )
    .toBe("/");
});
