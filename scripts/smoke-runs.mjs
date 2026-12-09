// Drives the release desktop window over WebView2's local debugging port: start, stream, cancel,
// failure, truncation, daemon stop (must stay stopped) and reconnect. Opens one window.
// Usage: node scripts/smoke-runs.mjs [--axe <axe.min.js>] [--screenshot <file.png>]
import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import assert from "node:assert/strict";

const option = (name) => {
  const index = process.argv.indexOf(name);
  return index < 0 ? null : process.argv[index + 1];
};
const release = resolve(import.meta.dirname, "..", "target", "release");
const data = mkdtempSync(join(tmpdir(), "forja-runs-smoke-"));
const port = 9333;
const env = {
  ...process.env,
  FORJA_DATA_DIR: data,
  FORJA_DAEMON_PATH: join(release, "forjad.exe"),
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
  WEBVIEW2_USER_DATA_FOLDER: join(data, "webview"),
};
const forjad = (command) => spawnSync(env.FORJA_DAEMON_PATH, [command], { env, encoding: "utf8" });
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

let dump;
async function until(what, probe, timeout = 20_000) {
  const deadline = Date.now() + timeout;
  for (;;) {
    const value = await probe().catch(() => null);
    if (value) return value;
    assert(Date.now() < deadline, `timed out waiting for ${what}; ${await dump?.()}`);
    await sleep(100);
  }
}

const ui = spawn(join(release, "forja.exe"), { env, stdio: "ignore" });
let daemon;
try {
  const page = await until("the debugging port", async () =>
    (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((target) => target.type === "page"));
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((done, fail) => ((socket.onopen = done), (socket.onerror = fail)));
  const pending = new Map();
  socket.onmessage = ({ data: raw }) => {
    const message = JSON.parse(raw);
    pending.get(message.id)?.(message);
  };
  let sequence = 0;
  const send = (method, params) =>
    new Promise((done) => {
      pending.set(++sequence, done);
      socket.send(JSON.stringify({ id: sequence, method, params }));
    });
  const evaluate = async (expression) => {
    const { result } = await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    assert(!result.exceptionDetails, result.exceptionDetails?.exception?.description);
    return result.result.value;
  };
  const text = (selector) => evaluate(`document.querySelector(${JSON.stringify(selector)})?.textContent ?? ""`);
  const shows = (selector, expected) => until(`${selector} to show ${expected}`, async () => (await text(selector)).includes(expected));
  const click = (label) =>
    until(`button ${label}`, () =>
      evaluate(`(() => {
        const button = [...document.querySelectorAll("button")].find((item) => item.textContent.trim() === ${JSON.stringify(label)} && !item.disabled);
        button?.click();
        return Boolean(button);
      })()`));
  const start = async (scenario) => {
    await evaluate(`(() => {
      const select = document.querySelector("#scenario");
      const index = [...select.options].findIndex((option) => option.text === ${JSON.stringify(scenario)});
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value").set.call(select, String(index));
      select.dispatchEvent(new Event("change", { bubbles: true }));
    })()`);
    await click("Start");
  };
  dump = () => evaluate(`location.href + " " + document.readyState + " " + document.documentElement?.outerHTML.slice(0, 2500)`);
  const checks = [];
  const passed = (name) => checks.push(name);

  await shows(".connection-label", "Online");
  await start("Keep running (to cancel)");
  await shows(".run-summary", "Running");
  await shows(".log", "ready");
  assert(await evaluate(`[...document.querySelectorAll("button")].find((b) => b.textContent.trim() === "Start").disabled`));
  passed("start, stream, second start blocked");
  await click("Cancel");
  await shows(".run-summary", "Cancelled");
  await shows(".run-summary", "cancelled by user");
  passed("cancel");

  await start("Fail on purpose");
  await shows(".run-summary", "Failed");
  await shows(".log", "crashing"); // stderr arrives in chunks interleaved with stdout
  assert(await text(".log-stderr"));
  passed("failure shows stderr");

  await start("Large output (4 MiB)");
  await shows(".run-summary", "Succeeded");
  await shows(".log-note", "limit reached");
  passed("truncation is visible");

  if (option("--screenshot")) {
    await start("Tree of 4 processes");
    await shows(".log", "pid ");
    await sleep(500);
    const { result } = await send("Page.captureScreenshot", {});
    writeFileSync(option("--screenshot"), Buffer.from(result.data, "base64"));
    await click("Cancel");
    await shows(".run-summary", "Cancelled");
  }

  let violations = null;
  if (option("--axe")) {
    await evaluate(readFileSync(option("--axe"), "utf8"));
    violations = await evaluate(`axe.run(document).then((r) => r.violations.map((v) => ({
      id: v.id, impact: v.impact, nodes: v.nodes.map((n) => n.target.join(" ")).slice(0, 5) })))`);
  }

  assert.equal(forjad("stop").status, 0);
  await shows(".connection-label", "Offline");
  await sleep(4000);
  assert.equal(forjad("status").stdout.trim(), "stopped", "polling revived the daemon");
  passed("daemon stays stopped");

  daemon = spawn(env.FORJA_DAEMON_PATH, ["run"], { env, stdio: "ignore" });
  await shows(".connection-label", "Online");
  await shows(".run-list", "Cancelled");
  passed("reconnects with history");

  console.log(JSON.stringify({ passed: checks, axeViolations: violations }, null, 2));
  socket.close();
} finally {
  ui.kill();
  forjad("stop");
  daemon?.kill();
  await sleep(1000);
  try {
    rmSync(data, { recursive: true, force: true });
  } catch {
    console.error(`left behind: ${data}`);
  }
}
