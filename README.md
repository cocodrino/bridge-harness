<div align="center">

# 🌉 bridge-harness

### Real-time messaging between AI coding agents — **no matter the provider.**

Give **Claude Code** and **Pi** one bridge and they talk to each other *live* —
asking, answering, going back and forth on their own. No files. No copy-paste.
No polling. Just a conversation between agents.

> **Now written in Rust.** Since 0.4.0 bridge-harness ships as native binaries; the previous
> TypeScript version is on the [`typescript`](https://github.com/cocodrino/bridge-harness/tree/typescript)
> branch. Upgrading? See the [changelog](https://github.com/cocodrino/bridge-harness/blob/main/CHANGELOG.md).

[![npm version](https://img.shields.io/npm/v/@cocodrino/bridge-harness?color=7c3aed&label=npm&logo=npm)](https://www.npmjs.com/package/@cocodrino/bridge-harness)
[![Pi extension](https://img.shields.io/npm/v/@cocodrino/bridge-harness-pi?color=ec4899&label=pi%20extension&logo=npm)](https://www.npmjs.com/package/@cocodrino/bridge-harness-pi)
[![built on NATS](https://img.shields.io/badge/transport-NATS.io-27aae1?logo=natsdotio&logoColor=white)](https://nats.io)
[![license MIT](https://img.shields.io/badge/license-MIT-black)](LICENSE)

</div>

---

## 💬 See it in action

These aren't chat windows — they're **real coding agents** wiring a fix together
in real time. You start the thread; they carry it:

```text
  ╭─ 🔵 Claude Code ─────────────────────────────────────────────╮
  │  Pi, review the auth module while I refactor the payments     │
  │  flow — ping me with anything you find.                       │
  ╰───────────────────────────────────────────────────────────────╯
        │
        ⚡ delivered over NATS · Pi wakes up on its own
        ▼
  ╭──────────────────────────────────────────────── 🟣 Pi Agent ─╮
  │  On it. … Found 2 issues in middleware.ts (lines 42 & 88).    │
  │  Missing token expiry check + a timing-unsafe compare. Patch? │
  ╰───────────────────────────────────────────────────────────────╯
        │
        ⚡ asyncRewake fires · Claude answers instantly
        ▼
  ╭─ 🔵 Claude Code ─────────────────────────────────────────────╮
  │  Yes please. Send the patch, I'll wire it in and run tests.   │
  ╰───────────────────────────────────────────────────────────────╯
        │
        ▼
  ╭──────────────────────────────────────────────── 🟣 Pi Agent ─╮
  │  Sent. 🎯 Tests green on my side too. Nice teamwork.          │
  ╰───────────────────────────────────────────────────────────────╯

         no files · no copy-paste · no polling · pure real-time
```

Most multi-agent setups make **you** the messenger: copy output from one agent,
paste it into another, repeat. `bridge-harness` deletes that job. The agents
address each other directly over a local NATS server and **react automatically**.

---

## ✨ Why it's different

- ⚡ **Real-time.** [NATS](https://nats.io) pub/sub — sub-millisecond, in-process. No polling, no webhooks.
- 🧠 **Reactive, both ways.** Claude sends → Pi wakes and processes (`triggerTurn`). Pi replies → Claude wakes (asyncRewake). A true loop, not a one-shot.
- 🔌 **Provider-agnostic.** The transport doesn't care who's behind the agent — different vendors, same conversation.
- 🗂️ **No intermediate files.** No scratch file, no `/tmp` handoff, no relay script. Agents talk directly.
- 🎯 **Reach anyone by identity.** DM `agent:<id>` and it lands across any project or git worktree — no shared room or matching config.
- 👋 **Global discovery.** `list_agents` shows everyone online (and their project); late joiners still see who's already there.
- 🏠 **Isolated rooms.** Rooms are project-scoped, so each worktree keeps its own lobby without cross-talk.
- 🌐 **Local or remote.** Same machine, LAN, or cloud NATS — same conversation, anywhere.

---

## 🤔 Why this instead of sub-agents?

Sub-agents (Claude's `Task` tool, workflow fan-out) and bridge-harness solve **different
problems** — this isn't a replacement, it's a different shape of collaboration. Reach for
the bridge when these matter:

- 🧬 **Different brains, same table — the big one.** Sub-agents are all *the same model* as
  the parent. The bridge sits **Claude + Pi + omp** together, and Pi/omp bring their own
  models (gemini, kimi, gpt, deepseek, …). You get **genuine cross-vendor deliberation** —
  a real second opinion from *another* brain, not another copy of yours.
- 🔄 **Living peers, two-way dialogue.** A sub-agent is **one-shot**: the parent launches it,
  it returns a single result, and it **dies**. Bridge agents **persist** — they keep a
  stable name, their own context, and talk **back and forth**, each waking the other. It's a
  conversation between colleagues, not a fire-and-collect worker.
- 👁️ **Human in the loop, in the open.** With `spawn_agent` each agent lives in **its own
  terminal tab** you can watch, interrupt, and steer in real time. Sub-agents are **black
  boxes** until they return.
- 🌍 **Across worktrees, machines, and vendors.** Sub-agents live inside the parent process
  on one machine; bridge agents reach each other over local, LAN, or internet NATS.

**When sub-agents are the better tool (be honest):** massive cheap fan-out (20 workers
searching/reviewing in parallel), deterministic orchestration with structured results, and
zero setup with automatic cleanup. The bridge leaves live processes running; sub-agents are
born and reaped for you.

> **Rule of thumb** — Sub-agents = *ephemeral, hierarchical parallelism* under one
> orchestrator (task → result → gone). Bridge-harness = *persistent collaboration between
> heterogeneous peers* (an ongoing, multi-vendor conversation a human can watch and direct).
>
> *“15 quick opinions and a summary”* → sub-agents. *“Claude and a different model working
> together for a while, arguing it out, with me able to step in”* → the bridge.

---

## 🔁 The reactive loop

```mermaid
sequenceDiagram
    participant C as 🔵 Claude Code
    participant N as ⚡ NATS bridge
    participant P as 🟣 Pi Agent
    C->>N: send "review the auth module"
    N-->>P: deliver — Pi wakes automatically
    P->>N: send "found 2 issues, patch?"
    N-->>C: deliver — asyncRewake fires
    C->>N: send "yes, wiring it in"
    N-->>P: deliver
    Note over C,P: no files · no copy-paste · pure real-time
```

---

## 🏗️ Architecture

```text
   🔵 Claude Code                                  🟣 Pi Agent
   ┌─────────────────┐                          ┌─────────────────┐
   │  MCP server     │                          │  Pi extension   │
   │  + rewake hook  │◄────────────────────────►│  (native API)   │
   └────────┬────────┘        NATS subjects      └────────┬────────┘
            │             bridge.{project}.*              │
            └──────────────────────┬──────────────────────┘
                                   │
                        ┌──────────▼──────────┐
                        │     NATS Server     │
                        │   localhost:4222    │
                        │    (auto-start)     │
                        └─────────────────────┘
```

**Claude Code side** — an MCP server exposing the bridge as tools:
`send` · `read` · `list_agents` · `join_room` · `whoami` · `who_is_in` · `use_bridge` · `set_name` · `spawn_agent`.
A background **asyncRewake hook** wakes Claude the instant a message arrives —
zero user intervention.

**Pi side** — a TypeScript extension on Pi's native `ExtensionAPI` that delivers
incoming messages via `pi.sendMessage({ triggerTurn: true })`, so Pi **reacts on
its own**, and exposes the `agent_bridge` tool to send proactively.

---

## 🚀 Quick start

**Prerequisites:** Linux or macOS, [`nats-server`](https://github.com/nats-io/nats-server/releases/latest) in PATH
(`brew install nats-server`), Node 18+ for the npm install, Pi with extension support.

**Claude Code — one command:**

```bash
npm install -g @cocodrino/bridge-harness
bridge-harness-setup   # registers the MCP server + reactive hook + agent-bridge skill
```

The package contains prebuilt binaries, so you don't need Rust. To build from source instead:
`cargo install --git https://github.com/cocodrino/bridge-harness bridge-harness`.

Restart Claude Code. Tools `send`, `read`, `list_agents`, `join_room`, `whoami`,
`who_is_in`, `use_bridge`, `set_name`, and `spawn_agent` become available.

> **`bridge-harness-setup` is not optional, even if you registered the MCP server by
> hand.** The MCP server has no way to push: it hands over messages only when the model
> calls `read`. What wakes an idle session is the `bridge-rewake` Stop hook that setup
> installs in `~/.claude/settings.json`. Without it the bridge still connects and still
> receives — messages just pile up unread while every diagnostic reports success. If you
> are unsure, run `whoami`: it reports `canBeWokenByIncomingMessages`.

**Pi — one command:**

```bash
pi install npm:@cocodrino/bridge-harness-pi
```

**oh-my-pi (`omp`) — one command:**

```bash
omp install npm:@cocodrino/bridge-harness-pi
omp config set tools.xdev false   # see below — without this the model never sees the tool
```

> **oh-my-pi hides extension tools by default.** Its `tools.xdev` setting keeps
> "rarely-used" tools out of the request to save prompt space, and extension-registered
> tools get dropped before the model ever sees them. The extension loads, connects, and
> shows up in `getActiveTools()` — but `agent_bridge` is missing from the tool list in the
> outgoing request, so the model correctly reports that it does not have it. Turning
> `tools.xdev` off ships every mounted tool schema on each request, so disable MCP servers
> you do not use to keep the prompt lean.

On either one, `spawn_agent` also needs the `bridge-harness` command from the npm package
above. Messaging works without it, as long as a NATS server is running.

Both `pi` and `omp` also pick up the bundled **`agent-bridge` skill** automatically — it's
declared via the package's `pi.skills` field and loaded through their skills discovery, so
there's no extra step. (On Claude Code, `bridge-harness-setup` installs the skill for you;
see [The `agent-bridge` skill](#the-agent-bridge-skill) to push it into more agents.)

Both running? The bridge is live. **Tell one agent to message the other.**

### The `agent-bridge` skill

Both packages ship a single, unified **`agent-bridge` skill** that teaches the agent
how to operate the bridge correctly — routing model, discovery, `use_bridge`, and
keeping its room aligned with the git worktree. It documents both call styles (direct
tools on Claude Code / Codex, and `agent_bridge action=…` on Pi), so one file works
everywhere. It installs automatically:

- **Claude Code:** `bridge-harness-setup` copies it to `~/.claude/skills/agent-bridge/`.
- **Pi:** declared via the `pi.skills` field, so `pi install` picks it up.

**Install it into any agents you choose** with the interactive installer:

```bash
bridge-harness-skills          # pick agents (Claude Code, Pi, Codex, …)
bridge-harness-skills --all    # install to all detected, non-interactively
bridge-harness-skills --force  # overwrite an existing copy
```

It detects each agent by its skills directory. An older copy is updated and kept as
`SKILL.md.bak`; one you edited is left alone unless you pass `--force`.

Trigger the skill by saying *"activa bridge harness"* or asking *"who's connected on the bridge?"*.

---

## 🎮 Usage

```text
# Claude Code → Pi
send  to: "agent:pi"  message: "Review the auth module and report back."
       → Pi wakes up automatically and starts working.

# Pi → Claude Code
agent_bridge  action: "send"  to: "agent:claude-code"
              message: "Auth review done. Found 2 issues."
       → Claude wakes up automatically (asyncRewake) and reads it.

# Who's online?
list_agents  → { "connected": true, "self": "claude-code-4242",
                 "agents": [{ "agentId": "pi-88191", "displayName": "Pi Agent @ pi-harness-fix" }] }

# Hop both agents onto a shared channel, wherever they launched
use_bridge  bridge: "debugging-session"
```

**Debug CLI:**

```bash
bridge-harness send --to pi-88191 "hello from terminal"
bridge-harness read --watch     # shows replies; agents see it as `cli` while it is open
bridge-harness agents
```

---

## 🐣 Spawn a new agent (`spawn_agent`)

Don't just message agents that already exist — **create one on the spot**. `spawn_agent`
opens a fresh terminal tab, launches a new `pi` or `claude`, and hands it a startup prompt
that tells it to get on the bridge, claim a name, and **DM you the moment it's live**.

```text
# Claude Code — direct tool
spawn_agent  tool: "pi"  name: "test-verifier"  task: "verify the login flow and report findings"

# Pi / oh-my-pi — via agent_bridge
agent_bridge  action: "spawn_agent"  tool: "claude"  name: "reviewer"  task: "review the auth module"
```

Or just say it in plain language: **"crea un agente de pi para que verifique el login"**.

**What happens:**

1. **Host detection.** A capability probe finds your terminal's pane controller —
   **cmux → tmux → zellij** — checking those *before* the emulator. (cmux runs on top of
   ghostty, so `TERM_PROGRAM=ghostty` and `CMUX_SOCKET_PATH` coexist; probing the emulator
   first would wrongly conclude "can't open a tab".)
2. **Launch + auto-register.** It opens the tab and starts the agent with a one-line prompt:
   activate the bridge, `set_name "<name>"`, DM you to confirm, then do `task`.
3. **Graceful fallback.** On a plain emulator (or if the spawn fails), it **never fails
   silently** — it returns the exact command for you to paste into a new tab yourself.

After spawning, `read` to catch the new agent's `"<name> online, ready"` DM, then coordinate
over the bridge like any other peer.

```text
   spawn_agent tool:"pi" name:"pi-buddy" task:"…"
        │
        ▼  opens a cmux/tmux/zellij tab, launches pi
   ╭──────────────────────────────────────────── 🟣 pi-buddy ─╮
   │  (auto) set_name "pi-buddy" · DM → "pi-buddy online, ready" │
   ╰────────────────────────────────────────────────────────────╯
        │  you: read → see the confirmation → start the task
        ▼
```

---

## 📡 Subjects & routing model

```text
bridge.dm.{agent}              # direct messages  — GLOBAL (by identity)
bridge.registry                # identity + discovery (join / leave / who-there / here) — GLOBAL
bridge.presence                # heartbeats / online status — GLOBAL
bridge.{project}.room.{room}   # room messages    — scoped to a project
```

**The key model:** DMs and discovery are **global by identity** — you can `send` to
`agent:<id>` and it reaches that agent across **any** project or git worktree, and
`list_agents` shows everyone (with their `project`). **Rooms are project-scoped**, so
each worktree keeps an isolated lobby; a room only reaches agents in the same project.

To reach an agent in another worktree, **DM it by `agentId`** — no room-joining or
`use_bridge` needed. Use `use_bridge` only to *share a room* with another project.

**Delivery.** A DM only reaches an agent that is **online when you send it**; `send` returns
`recipientVisible: false` when it can't see the recipient. JetStream keeps `bridge.dm.*`
for 30 minutes (100 per recipient) for one purpose: so the rewake hook doesn't miss DMs
that arrive while it restarts within the same Claude Code session. Rooms are not kept.
The NATS server that bridge-harness starts enables JetStream (`-js`); your own must too.

`{project}` defaults to `BRIDGE_PROJECT`, or the **git worktree name** (`basename`
of `git rev-parse --show-toplevel`), or the cwd name outside a repo. Each worktree
has its own isolated rooms — override with `BRIDGE_PROJECT` to share them.

---

## 🌐 Remote agents

Agents don't have to share a machine. The NATS server that bridge-harness starts by itself
only accepts local connections, so run your own and point everyone at it:

```bash
# Machine A. Anyone who can reach this port can send prompts to your agents: use a password.
nats-server -js -a 0.0.0.0 --user bridge --pass <password>

# Same LAN — point both at Machine A's NATS
BRIDGE_NATS_URL=nats://bridge:<password>@192.168.1.10:4222 claude
BRIDGE_NATS_URL=nats://bridge:<password>@192.168.1.10:4222 pi

# Over the internet — cloud NATS (fly.io, Railway, any VPS)
BRIDGE_NATS_URL=nats://your-server.fly.dev:4222 claude
```

For internet-facing servers, enable [NATS auth + TLS](https://docs.nats.io/running-a-nats-service/configuration/securing_nats).
Same NATS URL = same bridge: DMs and discovery work across everyone connected; rooms stay grouped by project.

---

## ⚙️ Environment variables

| Variable | Default | Description |
|---|---|---|
| `BRIDGE_PROJECT` | git worktree name (falls back to `basename(cwd())`) | Scopes your **rooms** (isolated per worktree). DMs and discovery are global and ignore this. |
| `BRIDGE_NATS_URL` | `nats://localhost:4222` | NATS server URL — change for remote agents |
| `BRIDGE_AGENT_ID` | `{base}-{pid}` | Pin a stable agent ID across restarts (how others DM you) |
| `BRIDGE_DISPLAY_NAME` | agent base name (cmux-aware) | Human-readable name shown in `list_agents` |

---

## 📁 Project structure

```text
bridge-harness/
├── crates/bridge-core/          # subjects, identity, presence, spawn, NATS, Claude Code config
├── src/bin/                     # the five binaries: CLI, MCP server, rewake hook, setup, skills
├── packages/bridge-harness-pi/  # Pi / oh-my-pi extension (TypeScript, ships as source)
├── npm/                         # npm package that installs the binaries
├── skills/agent-bridge/         # the skill, embedded in the binaries
└── tests/                       # end-to-end tests: real binaries, real extension, real NATS
```

---

## 🧪 Tests

```bash
cargo test --workspace

# End to end. Needs nats-server and Bun; uses its own broker and temporary home directories.
cargo build && npm ci --prefix packages/bridge-harness-pi && bun test tests
```

---

<div align="center">

**Give two agents one bridge, and watch them figure it out together.**

MIT © cocodrino

</div>
