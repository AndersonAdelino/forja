// Drives the release desktop window over WebView2's local debugging port: start, stream, cancel,
// failure, truncation, an OpenCode-runtime run against the FAKE ACP server (message, tool call, a
// pending permission that is denied, run finishes; no real LLM or login), an employee (hire, memory
// note, task, start, deny, review, accept, delete, remove), daemon stop (must stay stopped) and
// reconnect. Opens one window briefly. Honors CARGO_TARGET_DIR for the release dir.
// Usage: node scripts/smoke-runs.mjs [--axe <axe.min.js>] [--screenshot <file.png>]
import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { basename, join, resolve } from "node:path";
import assert from "node:assert/strict";

const option = (name) => {
  const index = process.argv.indexOf(name);
  return index < 0 ? null : process.argv[index + 1];
};
const release = join(process.env.CARGO_TARGET_DIR ?? resolve(import.meta.dirname, "..", "target"), "release");
const data = mkdtempSync(join(tmpdir(), "forja-runs-smoke-"));
const port = 9333;
const env = {
  ...process.env,
  FORJA_DATA_DIR: data,
  FORJA_DAEMON_PATH: join(release, "forjad.exe"),
  FORJA_OPENCODE_PATH: join(release, "fake-agent.exe"),
  FORJA_FAKE_ACP_MODE: "demo",
  FORJA_PERMISSION_TIMEOUT_SECS: "90",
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

// A throwaway repository for the project steps; removed in `finally`.
const repo = mkdtempSync(join(tmpdir(), "forja-project-smoke-"));
const git = (...args) => {
  const done = spawnSync("git", ["-c", "user.name=smoke", "-c", "user.email=smoke@example.invalid", ...args], { cwd: repo, encoding: "utf8" });
  assert.equal(done.status, 0, done.stderr);
};
git("init", "-q");
git("commit", "-q", "--allow-empty", "-m", "initial");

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
  const choose = (selector, label) =>
    evaluate(`(() => {
      const select = document.querySelector(${JSON.stringify(selector)});
      const index = [...select.options].findIndex((option) => option.text === ${JSON.stringify(label)});
      Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value").set.call(select, select.options[index].value);
      select.dispatchEvent(new Event("change", { bubbles: true }));
    })()`);
  const type = (selector, value) =>
    evaluate(`(() => {
      const input = document.querySelector(${JSON.stringify(selector)});
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, ${JSON.stringify(value)});
      input.dispatchEvent(new Event("input", { bubbles: true }));
    })()`);
  const typeArea = (selector, value) =>
    evaluate(`(() => {
      const input = document.querySelector(${JSON.stringify(selector)});
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set.call(input, ${JSON.stringify(value)});
      input.dispatchEvent(new Event("input", { bubbles: true }));
    })()`);
  // Runs axe-core on whatever is on screen now (the file is loaded once per page).
  const axe = async () => {
    if (!option("--axe")) return null;
    await evaluate(readFileSync(option("--axe"), "utf8"));
    return evaluate(`axe.run(document).then((r) => r.violations.map((v) => ({
      id: v.id, impact: v.impact, nodes: v.nodes.map((n) => n.target.join(" ")).slice(0, 5) })))`);
  };
  const startDisabled = () => evaluate(`[...document.querySelectorAll("button")].find((b) => b.textContent.trim() === "Start").disabled`);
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

  // Projects: a bad path is explained, a good one is listed, a run in it shows its branch.
  await type("#project-path", join(repo, "missing"));
  await click("Add project");
  await shows(".run-error", "cannot be used");
  await type("#project-path", repo);
  await click("Add project");
  await shows(".project-list", basename(repo));
  await choose("#scenario", "Write a file (needs a project)");
  await choose("#project", "No project");
  await shows("#start-hint", "Choose a project");
  assert(await evaluate(`[...document.querySelectorAll("button")].find((b) => b.textContent.trim() === "Start").disabled`));
  await choose("#project", basename(repo));
  await click("Start");
  await shows(".run-summary", "Succeeded");
  await shows(".run-meta", "forja/run-");
  await shows(".run-meta", basename(repo));
  passed("project added, run shows branch and worktree");

  // OpenCode runtime against the fake ACP server: prompt rules, mode warning, pending permission.
  await choose("#runtime", "OpenCode (real agent)");
  assert.equal(await evaluate(`document.querySelector("#model").value`), "opencode-go/deepseek-v4.1-flash");
  assert(await startDisabled(), "Start must wait for a prompt");
  await shows("#prompt-hint", "Write a prompt");
  await typeArea("#prompt", "x".repeat(65_537));
  await shows("#prompt-hint", "the limit is 65536 bytes");
  assert(await startDisabled(), "an oversized prompt must not start");
  await choose("#permission-mode", "Full access (allow everything)");
  await shows("#mode-help", "Warning: full access");
  await choose("#permission-mode", "Supervised (ask for every request)");
  await typeArea("#prompt", "create a file hello.txt containing hi");
  await click("Start");
  await shows(".permissions", "Waiting for you");
  await shows(".permission-info", "hello.txt");
  await shows(".permission-info", "kind: edit");
  const seconds = Number(/in (\d+) s/.exec(await text(".permission-timer"))?.[1]);
  assert(seconds > 0 && seconds <= 90, `countdown ${seconds}`);
  await shows(".log", "starting work");
  await shows(".log", "[tool] Write hello.txt");
  assert.match(await text('[role="alert"].sr-only'), /waiting for you/);
  assert(await evaluate(`[...document.querySelectorAll("button")].some((b) => b.textContent.trim() === "Cancel" && !b.disabled)`), "Cancel stays available");
  // Agent form and the permission panel are visible now: audit this state too.
  const agentViolations = await axe();
  await click("Deny");
  await shows(".run-summary", "Succeeded");
  await shows(".log", "perm=reject");
  await shows(".log", "[permission denied]");
  assert.equal(await evaluate(`document.querySelector(".permissions") === null`), true);
  passed("opencode runtime (fake ACP): message, tool call, pending permission, deny, run finishes");
  await choose("#runtime", "Test agent (fake)");

  // First Employee (fake ACP): the task's run uses the same live view and permission panel.
  await type("#employee-name", "Ada");
  await click("Hire");
  await shows(".team .project-list", "Ada");
  await typeArea("#note", "password=hunter2");
  await click("Add note");
  await shows(".memory .run-error", "password or key");
  await typeArea("#note", "end every file with the line # forja");
  await click("Add note");
  await shows(".memory .project-list", "# forja");
  await shows(".memory .run-hint", "1 / 50 notes");
  passed("employee hired, memory note added, credential-looking note refused in plain words");
  await type("#task-title", "Say hello");
  await typeArea("#task-description", "Create hello.txt containing hi");
  await click("Create task");
  await shows(".task-state", "Open");
  await click("Start task");
  await shows(".permissions", "Waiting for you");
  await shows(".task-state", "Running");
  await shows(".run-list .run-item[aria-current=true] .run-name", "OpenCode");
  assert.equal(await evaluate(`[...document.querySelectorAll(".tasks button")].some((b) => b.textContent.trim() === "Delete task")`), false, "a running task cannot be deleted");
  const runningViolations = await axe();
  await click("Deny");
  await shows(".run-summary", "Succeeded");
  await shows(".log", "perm=reject");
  await shows(".task-state", "Waiting for your review");
  await shows(".review", "Succeeded");
  await shows(".review", "No changes");
  await shows(".review", "Create hello.txt containing hi");
  const reviewViolations = await axe();
  passed("task started, permission denied, task waits for review with its evidence");
  await click("Accept");
  await shows(".task-state", "Accepted");
  assert.equal(await evaluate(`document.querySelector(".review") === null`), true);
  passed("task accepted");
  await click("Remove employee");
  await click("Remove employee");
  await shows(".team .run-error", "still has tasks");
  await click("Keep");
  await click("Delete task");
  await shows(".project-confirm", "result branches stay");
  const confirmViolations = await axe();
  await click("Delete task");
  await shows(".tasks", "No tasks yet");
  await click("Delete note");
  await click("Delete note");
  await shows(".memory .run-hint", "0 / 50 notes");
  await click("Remove employee");
  await click("Remove employee");
  await shows(".team", "No employees");
  passed("task and note deleted, employee removed after confirmation");

  await click("Remove");
  await shows(".project-confirm", "Files on disk are not deleted");
  await click("Remove");
  await shows(".empty-state", "No projects yet");
  passed("project removed after confirmation");

  if (option("--screenshot")) {
    await start("Tree of 4 processes");
    await shows(".log", "pid ");
    await sleep(500);
    const { result } = await send("Page.captureScreenshot", {});
    writeFileSync(option("--screenshot"), Buffer.from(result.data, "base64"));
    await click("Cancel");
    await shows(".run-summary", "Cancelled");
  }

  const violations = option("--axe")
    ? [...agentViolations, ...runningViolations, ...reviewViolations, ...confirmViolations, ...(await axe())]
    : null;

  assert.equal(forjad("stop").status, 0);
  await shows(".connection-label", "Offline");
  await sleep(4000);
  assert.equal(forjad("status").stdout.trim(), "stopped", "polling revived the daemon");
  passed("daemon stays stopped");

  daemon = spawn(env.FORJA_DAEMON_PATH, ["run"], { env, stdio: "ignore" });
  await shows(".connection-label", "Online");
  await shows(".run-list", "Cancelled");
  passed("reconnects with history");
  // A new window knows nothing about earlier runs: the labels come from the run records.
  await evaluate("location.reload()");
  await shows(".connection-label", "Online");
  await shows(".run-list", "OpenCode");
  assert.equal(await evaluate(`[...document.querySelectorAll(".run-name")].filter((n) => n.textContent === "OpenCode").length`), 2);
  passed("opencode runs keep their label after a reload");

  console.log(JSON.stringify({ passed: checks, axeViolations: violations }, null, 2));
  socket.close();
} finally {
  ui.kill();
  forjad("stop");
  daemon?.kill();
  await sleep(1000);
  try {
    rmSync(repo, { recursive: true, force: true });
  } catch {
    console.error(`left behind: ${repo}`);
  }
  try {
    rmSync(data, { recursive: true, force: true });
  } catch {
    console.error(`left behind: ${data}`);
  }
}
