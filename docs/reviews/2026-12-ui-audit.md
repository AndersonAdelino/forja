# UI/UX audit (v0.0.5)

Date: 2026-12-09. Method: release build with sample data (one project, one employee, one memory note, one task running with a pending permission), screenshots at 1280×800 and full page, plus a read of every UI source file. References: "Manual das Regras de Ouro para Plataformas SaaS", "Guia Definitivo de Arquitetura de Interface e Engenharia de UI para SaaS" (ideas only).

## Verdict

The app reads like a developer console, not a tool for managing employees. Everything is on one long page, in the order the features were built (Projects, Team, Runs, daemon metrics, event journal). The core loop (hire, assign, review) is scattered across it, and the one moment that needs the human (a permission request) is shown far below the task that caused it.

## What makes it confusing

| # | Problem | Where | Rule it breaks |
|---|---|---|---|
| 1 | No navigation: one scrolling page of five unrelated sections. | App.tsx | Recognition over recall; information architecture |
| 2 | A task in "Running" gives no sign that it waits for you. The permission panel is two screens lower, inside Runs. | Team.tsx, Runs.tsx | Visibility of system status |
| 3 | Two ways to run the agent: a Task, and Runs → Runtime "OpenCode" + prompt. They overlap and the second skips the employee. | Runs.tsx | Consistency; one way to do a thing |
| 4 | Developer tools are the default: "Test agent (fake)", "Print 200 lines", "Fail on purpose", daemon PID, IPC latency, raw `work_item_state` events. | Runs.tsx, App.tsx | Progressive disclosure |
| 5 | Forms are always open: the task form (title, description, byte counter, permission mode) and the note form take most of the Team section even when not used. | Team.tsx | Progressive disclosure, cognitive load |
| 6 | Permission mode is chosen when creating the task, labelled "Permissions when started", next to "Create task". | Team.tsx | Clarity; ask at the moment it matters |
| 7 | Full absolute paths repeated three times in one panel (worktree, request title, paths, log). | Runs.tsx | Noise |
| 8 | Activity log is raw text: `[tool] Write hello.txt (pending)`, `[permission pending] …`. | Runs.tsx | Match with the user's language |
| 9 | Review shows file names but no diff and no check results. | RunResult.tsx | Evidence before decision |
| 10 | Text as small as 9–10px, grey on dark (`#77776d`), buttons 10px monospace. | styles.css | WCAG contrast and target size |

## What makes it look "AI-made"

- Hero slogan "Core under control." with an uppercase monospace eyebrow over every section ("GIT REPOSITORIES", "AGENT RUNS", "SQLITE PERSISTENCE").
- Graph-paper grid background with a glow, numbered cards ("01"–"04"), a decorative dot in the footer.
- Monospace for everything, including labels and sentences; mono should be reserved for paths, branches and code.
- Marketing-style intro text inside a work tool.

## Proposed direction

**Layout**
- Left sidebar (about 240px, collapsible to icons): Inbox, Tasks, Team, Projects, and at the bottom System (daemon status, metrics, journal) and a Developer switch that reveals the test agent and raw runs.
- A project switcher at the top of the sidebar; every screen works inside the chosen project.
- Daemon status becomes a small dot plus text in the sidebar footer.

**Inbox as the home screen**
- One list of what needs you: permission requests (with Allow once / Deny inline) and tasks waiting for review.
- A badge on Inbox and in the window title when something waits; the countdown stays on the request.

**Tasks**
- A list (title, employee, state, updated) with a "New task" button; the form opens only when asked.
- Opening a task shows a side drawer (about 420px) with: description, live activity as readable rows (icon, action, short path, status), any pending request pinned at the top, and in review the evidence (diff, files, checks) with Accept / Reject.
- Permission mode chosen in the Start step, default Supervised, `auto_edits` explained in one line.

**Team**
- Employee cards (name, role, current task); memory notes inside the employee's drawer, collapsed by default, with the size shown.

**Projects**
- Add with a native folder picker (Tauri dialog plugin, one small official dependency) plus a typed path fallback.

**Visual system**
- System font (Segoe UI Variable) for interface text, 14px base, 12px minimum; monospace only for code, paths and branches.
- Plain dark background, no grid or glow; 1px low-contrast borders; one accent colour used only for actions and "needs you".
- Paths shortened in the middle, full value on hover and copy.
- Skeleton rows while loading; empty states with one sentence and one button.
- Buttons at least 32px high, 13px text; contrast AA everywhere.

**First run**
- A three-step checklist on the empty Inbox: Add a project, Hire an employee, Give the first task. It disappears after the first accepted task.

## Not taken from the guides (and why)

- Data tables with sticky headers, bulk actions, virtualisation: lists here have tens of rows, not thousands.
- NPS, CES, PQL, role-based onboarding, sample data, CRDT/IndexedDB sync: Forja is a local single-user desktop app, not a cloud SaaS.
- Command palette (Ctrl+K): useful later; not before the basic navigation exists.

## How to know it worked

- One timed walk-through by the owner of the core loop (add project → hire → task → answer a permission → review → accept), before and after, plus the 10-question SUS and one SEQ per step.
- axe stays at zero violations; the UI smoke covers the new screens.

## Screenshots

![Top of the page with sample data](assets/ui-v0.0.5-top.png)

![Runs with a pending permission](assets/ui-v0.0.5-runs.png)
