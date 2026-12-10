// Drives the release desktop window over WebView2's local debugging port through the real screens,
// against the FAKE ACP server (no real LLM or login): first-run setup, add a project (and the offer
// to prepare a folder), project checks, hire, memory note, task, start, deny a permission, testing,
// review with evidence, approve, another version, discard, cleanup, language switch, developer
// tools, daemon stop (must stay stopped) and reconnect. Opens one window briefly. Honors
// CARGO_TARGET_DIR for the release dir.
// Usage: node scripts/smoke-runs.mjs [--axe <axe.min.js>] [--screenshot-dir <dir>]
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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
  FAKE_ACP_MODE: "demo",
  FORJA_PERMISSION_TIMEOUT_SECS: "90",
  WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`,
  WEBVIEW2_USER_DATA_FOLDER: join(data, "webview"),
};
const forjad = (command) => spawnSync(env.FORJA_DAEMON_PATH, [command], { env, encoding: "utf8" });
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

let dump;
async function until(what, probe, timeout = 30_000) {
  const deadline = Date.now() + timeout;
  for (;;) {
    const value = await probe().catch(() => null);
    if (value) return value;
    assert(Date.now() < deadline, `timed out waiting for ${what}; ${await dump?.()}`);
    await sleep(100);
  }
}

// A throwaway repository, and a plain folder for the "prepare" offer; removed in `finally`.
const root = mkdtempSync(join(tmpdir(), "forja-project-smoke-"));
const repo = join(root, "loja-da-maria");
const plain = join(root, "fotos");
mkdirSync(repo);
mkdirSync(plain);
writeFileSync(join(plain, "leia.txt"), "oi\n");
writeFileSync(join(repo, "package.json"), `{"scripts":{"test":"node -e 0"}}\n`);
const git = (...args) => {
  const done = spawnSync("git", ["-c", "user.name=smoke", "-c", "user.email=smoke@example.invalid", ...args], { cwd: repo, encoding: "utf8" });
  assert.equal(done.status, 0, done.stderr);
};
git("init", "-q");
git("add", "package.json");
git("commit", "-q", "-m", "initial");

const shots = option("--screenshot-dir");
if (shots) mkdirSync(shots, { recursive: true });

const ui = spawn(join(release, "forja.exe"), { env, stdio: "ignore" });
let daemon;
try {
  const page = await until("the debugging port", async () =>
    (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((target) => target.type === "page"));
  const socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((done, fail) => ((socket.onopen = done), (socket.onerror = fail)));
  const pending = new Map();
  const consoleErrors = [];
  socket.onmessage = ({ data: raw }) => {
    const message = JSON.parse(raw);
    if (message.method === "Runtime.exceptionThrown") consoleErrors.push(message.params.exceptionDetails.text);
    if (message.method === "Log.entryAdded" && message.params.entry.level === "error") consoleErrors.push(message.params.entry.text);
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
  await send("Runtime.enable", {});
  await send("Log.enable", {});
  const resize = (width, height) => send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
  const text = (selector) =>
    evaluate(`[...document.querySelectorAll(${JSON.stringify(selector)})].map((e) => e.textContent).join(" | ")`);
  const shows = (selector, expected) => until(`${selector} to show ${expected}`, async () => (await text(selector)).includes(expected));
  const exists = (selector) => evaluate(`document.querySelector(${JSON.stringify(selector)}) !== null`);
  const disabled = (name) => evaluate(`document.querySelector('[data-do="${name}"]').disabled`);
  const clickOn = (selector) =>
    until(`click ${selector}`, () =>
      evaluate(`(() => {
        const element = document.querySelector(${JSON.stringify(selector)});
        if (!element || element.disabled) return false;
        element.click();
        return true;
      })()`));
  const click = (name) => clickOn(`[data-do="${name}"]`);
  const setValue = (selector, value) =>
    until(`field ${selector}`, () =>
      evaluate(`(() => {
        const input = document.querySelector(${JSON.stringify(selector)});
        if (!input) return false;
        Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value").set.call(input, ${JSON.stringify(value)});
        input.dispatchEvent(new Event(input.tagName === "SELECT" ? "change" : "input", { bubbles: true }));
        return true;
      })()`));
  // Runs axe-core on whatever is on screen now. Violations are collected under the screen's name.
  const violations = [];
  const axe = async (screen) => {
    if (!option("--axe")) return;
    await sleep(400); // let an entry animation finish before contrast is measured
    if (!(await evaluate("Boolean(window.axe)"))) await evaluate(readFileSync(option("--axe"), "utf8"));
    const found = await evaluate(`axe.run(document).then((r) => r.violations.map((v) => ({
      id: v.id, impact: v.impact, nodes: v.nodes.map((n) => n.target.join(" ")).slice(0, 5) })))`);
    violations.push(...found.map((item) => ({ screen, ...item })));
  };
  const shot = async (name) => {
    if (!shots) return;
    await sleep(900);
    const { result } = await send("Page.captureScreenshot", {});
    writeFileSync(join(shots, `${name}.png`), Buffer.from(result.data, "base64"));
  };
  dump = () => evaluate(`location.href + " " + document.querySelector("main")?.outerHTML.slice(0, 3000)`);
  const checks = [];
  const passed = (name) => checks.push(name);

  await resize(1280, 860);
  await until("the app", () => exists(".rail"));
  // Records every text steps 1 and 2 ever had, from the first paint of the reloaded page.
  await send("Page.enable", {});
  await send("Page.addScriptToEvaluateOnNewDocument", {
    source: `window.seenSteps = new Set(); new MutationObserver(() => {
      for (const step of document.querySelectorAll('[data-testid="step-1"], [data-testid="step-2"]')) window.seenSteps.add(step.textContent);
    }).observe(document, { subtree: true, childList: true, characterData: true });`,
  });
  await evaluate(`localStorage.clear(); localStorage.setItem("forja.lang", "pt-BR"); location.reload()`);

  // First run: no project yet, so the setup checklist is shown.
  await shows('[data-testid="step-2"]', "Conferindo o assistente");
  await shows('[data-testid="step-1"]', "Conferindo o controle");
  await axe("setup checking");
  await shot("setup-checking-pt-BR");
  await shows("h1", "Vamos preparar seu computador");
  await shows('[data-testid="step-1"]', "Git) instalado");
  await shows('[data-testid="step-2"]', "Conectar o assistente de IA");
  const seen = await evaluate("[...window.seenSteps]");
  assert(seen.some((step) => step.includes("Conferindo")), "the checking state was shown");
  assert(!seen.some((step) => step.includes("Instalar")), `told to install before knowing: ${seen}`);
  passed("setup says checking, never install, before the result");
  assert(await exists('[data-do="login"]') && await exists('[data-do="check-again"]'));
  await axe("setup");
  await shot("setup-pt-BR");
  passed("first run shows the setup checklist");

  // A folder without Git is explained and offered, never prepared on its own.
  await setValue("#project-path", join(root, "missing"));
  await click("add-path");
  await shows(".problem", "não pode ser usada");
  await setValue("#project-path", plain);
  await click("add-path");
  await shows('[data-testid="prepare"]', "Nada é apagado");
  await axe("prepare");
  await click("prepare");
  await shows('[data-testid="step-3"]', "Pasta do projeto escolhida");
  await click("skip");
  await until("home", () => exists('[data-screen="home"]'));
  passed("bad path explained, plain folder prepared on request, setup skipped");

  await click("nav-projects");
  await shows('[data-testid="project"]', "fotos");
  await clickOn('[data-testid="project"] [data-do="remove-project"]');
  await click("confirm");
  await shows("main", "Nenhum projeto ainda");
  await setValue("#project-path", repo);
  await click("add-path");
  await shows('[data-testid="project"]', basename(repo));
  await click("checks");
  await shows('[data-testid="suggestions"]', "Tests (npm)");
  await click("use-check");
  await click("remove-check");
  await click("add-check");
  await setValue('[data-field="name"]', "Pausa curta");
  await setValue('[data-field="program"]', "ping");
  await setValue('[data-field="args"]', "-n 7 127.0.0.1");
  await click("save-checks");
  await shows('[data-testid="project"] [role="status"]', "Salvo");
  await axe("projects");
  await shot("projects-pt-BR");
  passed("project added, suggestion offered, check edited and saved");

  await click("nav-team");
  await setValue("#employee-name", "Ada");
  await click("hire-submit");
  await shows('[data-testid="employee"]', "Livre");
  await click("memory");
  await setValue("#note", "password=hunter2");
  await click("add-note");
  await shows(".memory .problem", "senha ou chave");
  await setValue("#note", "end every file with the line # forja");
  await click("add-note");
  await shows('[data-testid="notes"]', "# forja");
  await axe("team");
  passed("employee hired, note added, credential-looking note refused in plain words");

  await click("nav-tasks");
  await click("new-task");
  await setValue("#task-title", "Adicionar página de contato");
  await setValue("#task-description", "Criar uma página de contato com o telefone da loja.");
  await axe("new task");
  await click("create-task");
  await shows('[data-testid="task-state"]', "Não começou");
  assert(await evaluate(`document.querySelector('input[value="supervised"]').checked`), "supervised is the default");
  await axe("task not started");
  await click("start");
  await shows('[data-testid="task-state"]', "Trabalhando");
  await shows(".request", "Ada quer mudar um arquivo");
  await shows('[data-testid="announce"]', "pedido de permissão");
  await axe("task running");

  await click("nav-home");
  await shows("h1", "Alguém precisa da sua resposta");
  await shows('[data-testid="hero"]', "hello.txt");
  const seconds = Number(/em (\d+) s/.exec(await text('[data-testid="countdown"]'))?.[1]);
  assert(seconds > 0 && seconds <= 90, `countdown ${seconds}`);
  await shows('[data-testid="station-working"]', "Adicionar página de contato");
  await axe("home permission");
  await shot("home-permission-pt-BR");
  await click("deny");
  passed("task started, permission shown first on Home, denied");

  await shows('[data-testid="station-testing"]', "Adicionar página de contato");
  await shows("h1", "testando");
  await axe("home testing");
  await shot("home-testing-pt-BR");
  await click("hero-open");
  await shows('[data-testid="task-state"]', "Testando");
  assert(await disabled("approve"), "approve waits for the checks");
  await shows('[data-testid="checks"]', "Pausa curta: rodando");
  await axe("review while testing");
  await shot("review-testing-pt-BR");
  passed("testing station from running evidence, approve disabled meanwhile");

  await shows('[data-testid="checks"]', "Pausa curta: passou");
  await click("nav-home");
  await shows("h1", "Uma tarefa espera por você");
  await shows('[data-testid="hero"]', "Todos os testes passaram");
  await shows('[data-testid="hero"]', "Nenhuma senha encontrada");
  await shows('[data-testid="hero"]', "1 arquivo mudou");
  await shows('[data-testid="station-seal"]', "esperando você");
  await axe("home review");
  await shot("home-pt-BR");
  await click("review");
  await shows('[data-testid="checks"]', "Nenhuma senha ou chave");
  await shows('[data-testid="files"]', "contact.html");
  await shows('[data-testid="files"]', "arquivo novo");
  await shows('[data-testid="activity"]', "Negado");
  await shows('[data-testid="activity"]', "starting work");
  assert.match(await text('[data-testid="activity"]'), /Write hello\.txtfeito/, "a tool update closes its call");
  await click("diff");
  await shows(".diff", "+<h1>Hi</h1>");
  await axe("review");
  await click("diff");
  await shot("review-pt-BR");
  await click("approve");
  await shows('[data-testid="stamp"]', "APROVADO");
  await shows('[data-testid="task-state"]', "Entregue");
  await axe("approved");
  await shot("review-approved-pt-BR");
  passed("review with evidence, files and diff, approved with the stamp");

  // A second employee and a task that is asked again, discarded and deleted.
  await click("nav-team");
  await click("hire");
  await setValue("#employee-name", "Bruno");
  await click("hire-submit");
  await shows('[data-testid="employee"]', "Bruno");
  await click("nav-tasks");
  await click("new-task");
  await setValue("#task-title", "Textos do rodapé");
  await setValue('form select', await evaluate(`[...document.querySelectorAll("form option")].find((o) => o.text === "Bruno").value`));
  await click("create-task");
  await click("start");
  await shows(".request", "Bruno quer mudar um arquivo");
  await click("nav-team");
  await shows('[data-testid="employee"]', "Trabalhando");
  await shot("team-working-pt-BR");
  await click("nav-tasks");
  await clickOn('[data-testid="task-row"]');
  await click("deny");
  await shows('[data-testid="checks"]', "Pausa curta: passou");
  await click("another");
  await shows('[data-testid="task-state"]', "Outra versão pedida");
  assert(await exists('[data-do="start"]'), "another version can be started");
  await click("discard");
  await axe("discard confirm");
  await click("confirm");
  await shows("main", "O resultado foi descartado");
  await click("delete-task");
  await click("confirm");
  await until("the task list", () => exists('[data-screen="tasks"]'));
  await axe("task list");
  await click("nav-team");
  await click("remove-employee");
  await click("confirm");
  await until("one employee", () => evaluate(`document.querySelectorAll('[data-testid="employee"]').length === 1`));
  await shot("team-pt-BR");
  passed("another version, discard with confirmation, delete task, remove employee");

  await click("nav-projects");
  await shows("main", "1 cópia de trabalhos");
  await click("cleanup");
  await axe("cleanup confirm");
  await click("confirm");
  await shows("main", "Nenhuma cópia antiga");
  passed("old copy cleaned up after confirmation");

  await click("nav-settings");
  await setValue("#language", "en");
  await shows("h1", "Settings");
  await shows(".rail", "Tasks");
  assert.equal(await evaluate("document.documentElement.lang"), "en");
  await axe("settings");
  assert(!(await exists("#scenario")), "developer tools are hidden by default");
  await clickOn("#developer");
  await setValue("#scenario", "1");
  await click("dev-start");
  await shows('[data-testid="dev-state"]', "Running");
  await shows(".log", "ready");
  await click("dev-cancel");
  await shows('[data-testid="dev-state"]', "Cancelled");
  await axe("developer");
  await click("nav-home");
  await shows("h1", "Nothing needs you now");
  await shows('[data-testid="station-delivered"]', "Adicionar página de contato");
  await axe("home en");
  await shot("home-en");
  await resize(720, 580);
  await shot("home-en-min-window");
  assert(await evaluate(`document.querySelector("main").scrollWidth <= document.querySelector("main").clientWidth`), "no horizontal scroll at the minimum window");
  await resize(1280, 860);
  passed("language switched, developer tools behind the switch, minimum window fits");

  assert.equal(forjad("stop").status, 0);
  await shows(".offline", "not answering");
  await sleep(4000);
  assert.equal(forjad("status").stdout.trim(), "stopped", "polling revived the daemon");
  passed("daemon stays stopped");

  daemon = spawn(env.FORJA_DAEMON_PATH, ["run"], { env, stdio: "ignore" });
  await until("reconnection", async () => !(await exists(".offline")));
  await evaluate("location.reload()");
  await shows(".rail", "Tasks");
  await shows('[data-testid="station-delivered"]', "Adicionar página de contato");
  assert(await exists('[data-screen="home"]'), "a skipped setup stays skipped");
  passed("reconnects with history; the language is remembered");

  assert.deepEqual(consoleErrors, [], "console errors (CSP included)");
  console.log(JSON.stringify({ passed: checks, axeViolations: option("--axe") ? violations : null }, null, 2));
  if (violations.length) process.exitCode = 1;
  socket.close();
} finally {
  ui.kill();
  forjad("stop");
  daemon?.kill();
  await sleep(1000);
  for (const folder of [root, data]) {
    try {
      rmSync(folder, { recursive: true, force: true });
    } catch {
      console.error(`left behind: ${folder}`);
    }
  }
}
