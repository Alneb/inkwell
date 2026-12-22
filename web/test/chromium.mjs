// The headless shell Playwright downloaded, whatever its versioned folder is called, else a
// system Chromium. Hardcoding the version broke every browser test after a Playwright upgrade.
import { existsSync, readdirSync } from "node:fs";
import { homedir } from "node:os";

export function chromiumPath() {
  const root = homedir() + "/.cache/ms-playwright";
  const installed = existsSync(root)
    ? readdirSync(root)
        .filter((d) => d.startsWith("chromium_headless_shell-"))
        .sort((a, b) => parseInt(b.split("-").pop(), 10) - parseInt(a.split("-").pop(), 10))
        .map((d) => `${root}/${d}/chrome-headless-shell-linux64/chrome-headless-shell`)
    : [];
  const exe = [...installed, "/usr/bin/chromium-browser", "/usr/bin/chromium"].find(existsSync);
  if (!exe) {
    console.error("no chromium found");
    process.exit(2);
  }
  return exe;
}
