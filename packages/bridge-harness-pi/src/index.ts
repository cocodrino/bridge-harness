import { createRequire } from "node:module";
import { existsSync, realpathSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

// IMPORTANT: no static `import ... from "nats"` (not even `import type`). Pi loads this
// extension through a symlink, and some hosts (e.g. Bun-based runtimes) try to resolve
// every import specifier — including type-only ones — from the symlink's directory, where
// nats isn't reachable, and fail before any code runs. So nats types are kept local and
// nats itself is resolved purely at runtime from this file's REAL path.
type NatsConnection = any;
type Subscription = any;

// Some Bun-based hosts (e.g. omp, Bun <= 1.4.x) cannot resolve bare specifiers whose
// package name contains a dot: `require("nkeys.js")` is misread as a file path, so
// loading `nats` dies with "Cannot find module 'nkeys.js'" deep inside nats-base-client.
// Node resolves those fine, so patch only when the bug is present: probe with
// require.resolve("nkeys.js") from this package's node_modules; if it throws, install a
// Module._resolveFilename hook mapping that one bare specifier to nkeys.js/nkeys.mjs (a
// self-contained ESM bundle — its lib/index.js + tweetnacl chain never enters the
// picture), located next to nats (npm hoists nkeys.js as nats' only runtime dep).
// The hook rewrites only this specifier; everything else passes through untouched.
type PatchableModule = {
  _resolveFilename?: (request: never, ...rest: unknown[]) => unknown;
} & Record<string, unknown>;

function installDottedSpecifierFallback(): void {
  let req: NodeRequire;
  try {
    req = createRequire(realpathSync(fileURLToPath(import.meta.url)));
  } catch {
    req = createRequire(import.meta.url);
  }

  // Already resolvable (Node, or a fixed Bun): nothing to do.
  try {
    req.resolve("nkeys.js");
    return;
  } catch {
    // Not resolvable — probe whether we can patch.
  }

  try {
    const nkeysEntry = join(dirname(req.resolve("nats")), "..", "nkeys.js", "nkeys.mjs");
    if (!existsSync(nkeysEntry)) return;
    const nodeModule = require("node:module") as PatchableModule;
    const orig = nodeModule._resolveFilename;
    if (typeof orig !== "function") return;
    nodeModule._resolveFilename = (request: never, ...rest: unknown[]) =>
      request === "nkeys.js" ? nkeysEntry : orig(request, ...rest);
  } catch {
    // Host without a patchable module loader: leave resolution as-is; loadNats() will
    // surface the original error if nats genuinely can't load.
  }
}

// Resolve nats from this file's real path (the package's node_modules), not the symlink
// dir. Falls back progressively if the host exposes import.meta / require differently.
function loadNats(): { connect: (opts: Record<string, unknown>) => Promise<NatsConnection> } {
  installDottedSpecifierFallback();
  // Prefer this file's REAL path (the package's node_modules, not the symlink dir);
  // every base is tried independently so a realpath failure doesn't skip the rest.
  const bases: (string | URL)[] = [];
  try {
    bases.push(realpathSync(fileURLToPath(import.meta.url)));
  } catch {
    // realpath unavailable — fall through to the raw URL
  }
  bases.push(import.meta.url);
  for (const base of bases) {
    try {
      return createRequire(base)("nats");
    } catch {
      // try next base
    }
  }
  return require("nats");
}

const { connect } = loadNats();

// nats.js ignores credentials in the URL, so they are passed separately. That also keeps
// them out of the address we print.
const { NATS_URL, NATS_CREDENTIALS } = (() => {
  const raw = process.env.BRIDGE_NATS_URL || "nats://localhost:4222";
  const { protocol, username, password, host } = new URL(raw.includes("://") ? raw : `nats://${raw}`);
  return {
    NATS_URL: `${protocol}//${host}`,
    NATS_CREDENTIALS: username ? { user: decodeURIComponent(username), pass: decodeURIComponent(password) } : {},
  };
})();
const PRESENCE_INTERVAL_MS = 30_000;

// nats.js gives up after 10 reconnect attempts by default and closes the connection.
// A Pi session outlives any broker restart, so giving up would leave it permanently deaf.
// Retry forever — an idle reconnect loop costs nothing and there is no other transport.
const NATS_CONNECT_OPTIONS = {
  servers: NATS_URL,
  ...NATS_CREDENTIALS,
  maxReconnectAttempts: -1,
  reconnectTimeWait: 2_000,
  waitOnFirstConnect: true,
};

/** Publish without allowing a terminally closed connection to crash the Pi process. */
export function publishIfOpen(connection: NatsConnection | null, subject: string, data: Uint8Array): boolean {
  if (!connection || connection.isClosed?.()) return false;
  try {
    connection.publish(subject, data);
    return true;
  } catch (error) {
    // The connection can close between isClosed() and publish(). Preserve unrelated errors.
    if (connection.isClosed?.() || (error as { code?: unknown })?.code === "CONNECTION_CLOSED") return false;
    throw error;
  }
}

function getProject(): string {
  if (process.env.BRIDGE_PROJECT) return process.env.BRIDGE_PROJECT;
  const { basename } = require("node:path");
  // Use the git worktree root so each worktree gets its own isolated namespace,
  // stable regardless of which subdirectory the agent launches from.
  try {
    const { execFileSync } = require("node:child_process");
    const top = execFileSync("git", ["rev-parse", "--show-toplevel"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    if (top) return basename(top);
  } catch {
    // not a git repo, or git unavailable — fall back to the cwd name
  }
  return basename(process.cwd());
}

function generateAgentId(base: string): string {
  if (process.env.BRIDGE_AGENT_ID) return process.env.BRIDGE_AGENT_ID;
  // process.pid is a BAD anchor for Pi: the host may run tool calls in short-lived
  // processes, so the id would change per call and DMs would land in a dead mailbox.
  // Prefer a stable per-session anchor. Under cmux, every process in a surface shares
  // the same CMUX_SURFACE_ID (unique per surface, so no collisions) — use it.
  const surface = process.env.CMUX_SURFACE_ID;
  if (surface) return `${base}-${surface.slice(0, 8).toLowerCase()}`;
  // Outside cmux, fall back to pid. If that drifts on your host, set BRIDGE_AGENT_ID
  // to pin a stable, unique identity.
  return `${base}-${process.pid}`;
}

// When running under cmux, label the agent with the current surface name so multiple
// Pi instances are distinguishable on the bridge. BRIDGE_DISPLAY_NAME always wins.
function getCmuxSurfaceName(): string | null {
  const surfaceId = process.env.CMUX_SURFACE_ID;
  if (!surfaceId) return null;
  const bin = process.env.CMUX_BUNDLED_CLI_PATH ?? "cmux";
  try {
    const { execFileSync } = require("node:child_process");
    const out: string = execFileSync(bin, ["tree", "--all", "--json"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    });
    let raw: string | null = null;
    const walk = (node: unknown): void => {
      if (!node || typeof node !== "object") return;
      const n = node as Record<string, unknown>;
      if (n.here === true && typeof n.title === "string") raw = n.title as string;
      for (const key of Object.keys(n)) {
        const v = n[key];
        if (Array.isArray(v)) v.forEach(walk);
        else if (v && typeof v === "object") walk(v);
      }
    };
    walk(JSON.parse(out));
    // Custom name only if it's a short slug, not a dynamic agent task title.
    if (raw) {
      const startsWithGlyph = /^[^\p{L}\p{N}]/u.test(raw);
      const clean = (raw as string).replace(/\s+/g, " ").trim();
      if (!startsWithGlyph && clean.length > 0 && clean.length <= 24 && clean.split(" ").length <= 2) {
        return clean;
      }
    }
  } catch {
    // cmux CLI unavailable — fall through to the id-based label
  }
  return `cmux:${surfaceId.slice(0, 8).toLowerCase()}`;
}

function getDisplayName(fallback: string): string {
  if (process.env.BRIDGE_DISPLAY_NAME) return process.env.BRIDGE_DISPLAY_NAME;
  const surface = getCmuxSurfaceName();
  return surface ? `${fallback} @ ${surface}` : fallback;
}

function makeSubjects(project: string) {
  return {
    // Rooms are project-scoped (isolated per worktree).
    room: (room: string) => `bridge.${project}.room.${room}`,
    roomWildcard: () => `bridge.${project}.room.*`,
    // DMs and discovery are GLOBAL — reachable by identity across any project.
    dm: (agentId: string) => `bridge.dm.${agentId}`,
    presence: () => `bridge.presence`,
    registry: () => `bridge.registry`,
  };
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

function encode(data: unknown): Uint8Array {
  return encoder.encode(JSON.stringify(data));
}

function decode(data: Uint8Array): unknown {
  return JSON.parse(decoder.decode(data));
}

interface AgentInfo {
  agentId: string;
  displayName: string;
  project?: string;
  rooms: Set<string>;
  // Memorable DM handles this agent also answers to (from set_name).
  aliases: Set<string>;
}

interface InboxMessage {
  from: string;
  content: string;
  timestamp: number;
}

// ---- Agent spawning: delegated to the Rust `bridge-harness` CLI ----
// The Pi extension is a host-bound TypeScript API (ExtensionAPI) and cannot be
// ported to Rust. Its spawn logic therefore lives in the Rust core
// (`bridge-harness spawn`), and this shim just shells out to it. The Rust
// side owns the capability probe, the single-line startup prompt, shell
// quoting, and the cmux/tmux/zellij backends — one source of truth.
interface SpawnResult {
  spawned: boolean;
  backend: "cmux" | "tmux" | "zellij" | "emulator";
  detail: string;
  manualCommand?: string;
  shell: string;
}

function spawnAgentViaRust(
  tool: "pi" | "claude",
  name: string,
  task: string,
  requester: string,
  requesterDisplay?: string,
): SpawnResult {
  const { execFileSync } = require("node:child_process");
  const out = execFileSync(
    "bridge-harness",
    [
      "spawn",
      "--tool", tool,
      "--name", name,
      "--task", task,
      "--requester", requester,
      ...(requesterDisplay ? ["--requester-display", requesterDisplay] : []),
    ],
    { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
  );
  return JSON.parse(out) as SpawnResult;
}

export default function bridgeExtension(pi: ExtensionAPI) {
  const agentId = generateAgentId("pi");
  // Mutable so `set_name` can update the human-readable name at runtime.
  let displayName = getDisplayName("Pi Agent");
  // Mutable so `use_bridge` can move us to another namespace at runtime.
  let project = getProject();
  let sub = makeSubjects(project);

  let nc: NatsConnection | null = null;
  // `nc` stays set while nats.js retries, so it can't tell an outage from being online.
  let connected = false;
  // Set once nats.js stops retrying, e.g. because the server rejects our credentials.
  let gaveUp = false;
  const notConnectedError = () =>
    "Not connected to NATS. The bridge is down, so who is online is unknown; " +
    (gaveUp
      ? "it will not reconnect by itself. Check the NATS server and BRIDGE_NATS_URL, then restart this session."
      : "it reconnects automatically. Try again later.");
  // Every NATS subscription we hold, so we can tear them down when switching bridges.
  let trackedSubs: Subscription[] = [];
  // Extra DM aliases (memorable names) this agent also answers to, set via set_name.
  const dmAliases = new Set<string>();
  let presenceInterval: ReturnType<typeof setInterval> | null = null;
  let isProcessingTurn = false;
  // Pending messages that arrived mid-turn. Drained by `read` or flushed on agent_end.
  const inbox: InboxMessage[] = [];
  const roster = new Map<string, AgentInfo>();
  // Resolve a DM target (an agentId OR a set_name alias) to its roster entry, so the
  // "not visible" warning doesn't fire for a name that IS reachable.
  const resolveAgent = (target: string): AgentInfo | undefined => {
    const direct = roster.get(target);
    if (direct) return direct;
    for (const a of roster.values()) if (a.aliases.has(target)) return a;
    return undefined;
  };
  // Pi receives every room via the wildcard subscription (for delivery), but for
  // *presence* it joins the project room by default — the shared lobby other agents
  // can find it in. Explicit join_room calls add more rooms here.
  const joinedRooms = new Set<string>([project]);

  function stopPresenceHeartbeat() {
    if (presenceInterval) {
      clearInterval(presenceInterval);
      presenceInterval = null;
    }
  }

  function publish(subject: string, data: Uint8Array): boolean {
    return publishIfOpen(nc, subject, data);
  }

  function publishRegistry(
    type: "join" | "leave" | "room-join" | "room-leave" | "who-there",
    room?: string,
  ) {
    publish(sub.registry(), encode({ type, agentId, displayName, project, room, aliases: [...dmAliases], timestamp: Date.now() }));
  }

  // Identity response to a who-there query, carrying every room we're in.
  function publishHere() {
    publish(
      sub.registry(),
      encode({ type: "here", agentId, displayName, project, rooms: [...joinedRooms], aliases: [...dmAliases], timestamp: Date.now() }),
    );
  }

  function applyRegistryEvent(event: {
    type: string; agentId: string; displayName: string; project?: string; room?: string; rooms?: string[]; aliases?: string[];
  }) {
    if (event.agentId === agentId) return;
    if (event.type === "who-there") {
      // A peer is discovering — answer with our identity.
      publishHere();
      return;
    }
    if (event.type === "here") {
      roster.set(event.agentId, {
        agentId: event.agentId,
        displayName: event.displayName,
        project: event.project,
        rooms: new Set(event.rooms ?? []),
        aliases: new Set(event.aliases ?? []),
      });
      return;
    }
    if (event.type === "join") {
      // A "join" re-announce (e.g. after set_name) shouldn't wipe rooms we already know.
      const existing = roster.get(event.agentId);
      roster.set(event.agentId, {
        agentId: event.agentId,
        displayName: event.displayName,
        project: event.project,
        rooms: existing?.rooms ?? new Set(),
        aliases: new Set(event.aliases ?? []),
      });
    } else if (event.type === "leave") {
      roster.delete(event.agentId);
    } else if (event.type === "room-join" && event.room) {
      roster.get(event.agentId)?.rooms.add(event.room);
    } else if (event.type === "room-leave" && event.room) {
      roster.get(event.agentId)?.rooms.delete(event.room);
    }
  }

  function deliverMessage(content: string) {
    // We're about to trigger (or steer into) a turn, so mark it active. This makes
    // subsequent incoming messages buffer instead of interrupting. Reset on agent_end.
    isProcessingTurn = true;
    pi.sendMessage(
      { content, customType: "bridge-delivery", display: false },
      { triggerTurn: true, deliverAs: "steer" }
    );
  }

  function formatMessage(msg: InboxMessage): string {
    return `[Bridge] Message from ${msg.from}: ${msg.content}`;
  }

  // Deliver every buffered message as a single steer, emptying the inbox.
  function flushInbox() {
    if (inbox.length === 0) return;
    const batch = inbox.splice(0);
    deliverMessage(batch.map(formatMessage).join("\n"));
  }

  function handleIncoming(payload: { from: string; content: string }) {
    const msg: InboxMessage = { from: payload.from, content: payload.content, timestamp: Date.now() };
    inbox.push(msg);
    // Idle → wake the agent immediately (preserves push behavior). Mid-turn → leave
    // it buffered so we don't interrupt; the agent pulls it via `read` or gets it
    // flushed on agent_end.
    if (!isProcessingTurn) flushInbox();
  }

  async function subscribeToIncoming(nc: NatsConnection) {
    const dmSub = nc.subscribe(sub.dm(agentId));
    // Always subscribe to canonical "pi" so agents can reach us without knowing the dynamic ID
    const canonicalDmSub = nc.subscribe(sub.dm("pi"));
    const roomSub = nc.subscribe(sub.roomWildcard());
    const registrySub = nc.subscribe(sub.registry());
    trackedSubs.push(dmSub, canonicalDmSub, roomSub, registrySub);

    for (const subscription of [dmSub, canonicalDmSub, roomSub]) {
      (async () => {
        for await (const msg of subscription) {
          try {
            handleIncoming(decode(msg.data) as { from: string; content: string });
          } catch {}
        }
      })();
    }

    (async () => {
      for await (const msg of registrySub) {
        try {
          applyRegistryEvent(decode(msg.data) as { type: string; agentId: string; displayName: string; project?: string; room?: string; rooms?: string[]; aliases?: string[] });
        } catch {}
      }
    })();
  }

  // Subscribe to a DM alias subject so agent:<name> also reaches this agent.
  function subscribeDmAlias(conn: NatsConnection, name: string) {
    const aliasSub = conn.subscribe(sub.dm(name));
    trackedSubs.push(aliasSub);
    (async () => {
      for await (const msg of aliasSub) {
        try { handleIncoming(decode(msg.data) as { from: string; content: string }); } catch {}
      }
    })();
  }

  // Move to a different project's ROOM space at runtime. DMs and discovery are global,
  // so this only changes which project's rooms/lobby we're in (to share an isolated room
  // with agents in another worktree). Idempotent if already there.
  async function switchBridge(newProject: string): Promise<string> {
    const target = newProject.trim();
    if (!nc) return "Not connected to NATS";
    if (!target) return `Bridge name cannot be empty (still on "${project}")`;
    if (target === project) return `Already on bridge "${project}"`;
    const oldProject = project;

    // Leave the current project's rooms cleanly.
    publishRegistry("leave");

    // Tear down subscriptions. Global subs (dm/registry/presence) are re-created with
    // identical subjects; only the room wildcard actually changes project.
    for (const s of trackedSubs) {
      try { s.unsubscribe(); } catch {}
    }
    trackedSubs = [];
    // Roster and inbox are NOT cleared — they're global and stay valid across the switch.
    joinedRooms.clear();
    joinedRooms.add(target);

    // Switch project and re-wire (mirrors session_start).
    project = target;
    sub = makeSubjects(project);
    if (!publish(sub.presence(), encode({ agent: agentId, status: "active", project }))) {
      return "Not connected to NATS";
    }
    publishRegistry("join");
    publishRegistry("room-join", project);
    await subscribeToIncoming(nc);
    // Re-subscribe any name aliases (their subs were torn down above).
    for (const name of dmAliases) subscribeDmAlias(nc, name);
    publishRegistry("who-there");

    return `Switched to project "${target}" (from "${oldProject}") for rooms. Note: DMs already reach any agent by ID across projects — use_bridge is only needed to share a room.`;
  }

  // Re-broadcast who we are and re-discover peers. Run at boot and again after every
  // reconnect: while we were away the other agents aged us out of their rosters (presence
  // has a TTL) and their `join`/`here` events were not retained, so both sides must
  // re-introduce themselves or they stay mutually invisible despite being connected.
  function announceIdentity() {
    if (!publish(sub.presence(), encode({ agent: agentId, status: "active", project }))) return;
    publishRegistry("join");
    for (const room of joinedRooms) publishRegistry("room-join", room);
    publishRegistry("who-there");
  }

  // nats.js restores subscriptions on reconnect but says nothing about it on the wire.
  function watchConnectionStatus(conn: NatsConnection) {
    (async () => {
      for await (const status of conn.status()) {
        if (status.type === "reconnect") {
          connected = true;
          console.error("[bridge-harness-pi] Reconnected to NATS — re-announcing identity.");
          // Any "leave" sent during the outage was missed; live peers answer the roll call.
          roster.clear();
          try { announceIdentity(); } catch {}
        } else if (status.type === "disconnect") {
          connected = false;
          console.error("[bridge-harness-pi] Lost the NATS connection — retrying until it returns.");
        }
      }
    })().catch(() => {});
    // Not tied to the loop above: nats.js leaves a waiting status() iterator hanging on close.
    void conn.closed().then(() => {
      if (nc !== conn) return;
      nc = null;
      connected = false;
      gaveUp = true;
      stopPresenceHeartbeat();
      console.error("[bridge-harness-pi] NATS closed the connection for good — restart this session to reconnect.");
    });
  }

  pi.on("session_start", async () => {
    gaveUp = false;
    try {
      nc = await connect(NATS_CONNECT_OPTIONS);
      connected = true;
      watchConnectionStatus(nc);

      // Register identity
      publish(sub.presence(), encode({ agent: agentId, status: "active", project }));
      publishRegistry("join");
      // Join the project room (shared lobby) by default for presence.
      publishRegistry("room-join", project);

      presenceInterval = setInterval(() => {
        try {
          if (!publish(sub.presence(), encode({ agent: agentId, status: "active", project }))) {
            stopPresenceHeartbeat();
          }
        } catch (error) {
          stopPresenceHeartbeat();
          console.error(`[bridge-harness-pi] NATS heartbeat publish failed: ${error instanceof Error ? error.message : String(error)}`);
        }
      }, PRESENCE_INTERVAL_MS);

      await subscribeToIncoming(nc);

      // Discover agents that connected before us (registry events aren't retained).
      // Must run AFTER subscribing so we receive the `here` responses.
      publishRegistry("who-there");
    } catch (err) {
      gaveUp = !nc;
      // Pi only connects to NATS — it never starts it (the Claude/MCP side does, via its
      // bundled auto-start). So a failure here almost always means no server is up. Print
      // a clear, actionable hint instead of a raw stack trace.
      const isLocal = /localhost|127\.0\.0\.1/.test(NATS_URL);
      console.error(
        `[bridge-harness-pi] Could not reach NATS at ${NATS_URL}.\n` +
        (isLocal
          ? `No server appears to be running. Start one (JetStream is required for reliable Claude Code wakes):\n` +
            `  nats-server -js -a 127.0.0.1\n` +
            `Or launch the Claude Code side — it auto-starts NATS for both agents:\n` +
            `  bridge-harness-mcp\n`
          : `Check the server is up and reachable, or override BRIDGE_NATS_URL.\n`) +
        `Original error: ${err instanceof Error ? err.message : String(err)}`
      );
    }
  });

  pi.on("agent_end", () => {
    isProcessingTurn = false;
    // Safety net: deliver anything the agent didn't pull via `read` during its turn.
    flushInbox();
  });

  pi.on("session_shutdown", async () => {
    stopPresenceHeartbeat();
    const connection = nc;
    if (!connection) return;
    publishRegistry("leave");
    publish(sub.presence(), encode({ agent: agentId, status: "offline", project }));
    nc = null;
    try {
      if (!connection.isClosed?.()) await connection.drain();
    } catch {
      // The broker may close between the guarded publishes and drain.
    }
  });

  pi.registerTool({
    name: "agent_bridge",
    label: "Agent Bridge",
    description:
      "Communicate with other AI agents over the NATS bridge. To message a specific agent " +
      "(e.g. a Claude Code reviewer), DM it: action=send, to=\"agent:<agentId>\". DMs are " +
      "GLOBAL — they reach the agent by identity across ANY project/git-worktree. Rooms " +
      "(to=\"room:<name>\") are scoped to YOUR project only. Use action=list_agents to " +
      "discover who's online (across all projects) and their exact agentId + project.",
    parameters: {
      type: "object",
      properties: {
        action: {
          type: "string",
          enum: ["send", "list_agents", "whoami", "join_room", "read", "use_bridge", "set_name", "spawn_agent"],
          description:
            "send: message an agent (agent:<id>, global) or room (room:<name>, your project). " +
            "list_agents: who's online across all projects. whoami: your identity. read: pull " +
            "buffered messages. join_room: join a room in your project. use_bridge: (rarely " +
            "needed) join another project's room space. set_name: give yourself a memorable, " +
            "stable handle so others can reach you as agent:<name>. spawn_agent: launch a NEW " +
            "agent (pi/claude) in a fresh terminal tab that auto-registers and reports back to you.",
        },
        to: { type: "string", description: '"agent:claude-code-9x2k" (global DM, preferred to reach a specific agent) or "room:venflowapp" (your project only)' },
        message: { type: "string", description: "Message content for send" },
        room: { type: "string", description: "Room name for join_room (scoped to your own project)" },
        bridge: { type: "string", description: "For use_bridge: the project/room-space to join — usually basename of your current git worktree (to realign rooms after moving worktrees), or another agent's project to share a room. Not needed for DMs (global)." },
        name: { type: "string", description: "For set_name: a memorable, unique handle (e.g. \"auth-reviewer\"). For spawn_agent: the handle the NEW agent will claim and how you'll address it." },
        tool: { type: "string", enum: ["pi", "claude"], description: "For spawn_agent: which agent CLI to launch." },
        task: { type: "string", description: "For spawn_agent: what the new agent should do, in plain language." },
      },
      required: ["action"],
    } as any,
    async execute(_toolCallId, args, _signal, _onUpdate, _ctx) {
      const { action, to, message, room, bridge, name, tool, task } = args as {
        action: string; to?: string; message?: string; room?: string; bridge?: string; name?: string; tool?: "pi" | "claude"; task?: string;
      };

      // The agent is calling a tool, so a turn is active: buffer incoming messages.
      isProcessingTurn = true;

      if (action === "whoami") {
        const identity = {
          agentId, displayName, project, rooms: [...joinedRooms], aliases: [...dmAliases],
          worktreeHint:
            `Rooms are scoped to "${project}" (the git worktree captured at launch). If your ` +
            `current working directory is a DIFFERENT worktree, run ` +
            "`basename \"$(git rev-parse --show-toplevel)\"` — if it differs from \"" + project + "\", " +
            `use action "use_bridge" with that name to move your rooms there. DMs by agentId work regardless.`,
        };
        return {
          content: [{ type: "text", text: JSON.stringify(identity, null, 2) }],
          details: identity,
        };
      }

      if (action === "read") {
        const messages = inbox.splice(0);
        return {
          content: [{ type: "text", text: JSON.stringify(messages, null, 2) }],
          details: { messages },
        };
      }

      if (action === "use_bridge" && bridge) {
        const result = await switchBridge(bridge);
        return {
          content: [{ type: "text", text: JSON.stringify({ ok: true, result }) }],
          details: { ok: true, result },
        };
      }

      if (action === "spawn_agent" && tool && name && task) {
        let result: SpawnResult;
        try {
          result = spawnAgentViaRust(tool, name.trim(), task, agentId, displayName);
        } catch (err) {
          const msg = err instanceof Error ? err.message : String(err);
          const summary = {
            ok: false, spawned: false, backend: "emulator", detail: `bridge-harness CLI failed: ${msg}`,
            note: "Spawning needs the bridge-harness CLI on PATH. Install it with `npm install -g @cocodrino/bridge-harness` and retry.",
          };
          return { content: [{ type: "text", text: JSON.stringify(summary, null, 2) }], details: summary };
        }
        const summary = result.spawned
          ? { ok: true, spawned: true, agent: name, backend: result.backend, detail: result.detail,
              note: `"${name}" will set_name and DM you (${agentId}) when active. Use action=read to catch it.` }
          : { ok: false, spawned: false, backend: result.backend, detail: result.detail,
              manualCommand: result.manualCommand,
              note: `Could not open a tab here. Run manualCommand in a new tab yourself; the agent will DM you (${agentId}) once active.` };
        return { content: [{ type: "text", text: JSON.stringify(summary, null, 2) }], details: summary };
      }

      // The roster is only a local cache: without this an outage reads as "nobody is online".
      const needsBroker = action === "send" || action === "list_agents";
      if (!nc || (needsBroker && !connected)) {
        const error = {
          ...(action === "send" ? { ok: false } : {}),
          connected: false,
          error: notConnectedError(),
        };
        return {
          content: [{ type: "text", text: JSON.stringify(error) }],
          details: error,
        };
      }

      if (action === "set_name" && name) {
        const n = name.trim();
        if (!n) {
          return { content: [{ type: "text", text: JSON.stringify({ error: "Name cannot be empty" }) }], details: { error: "empty" } };
        }
        displayName = n;
        if (!dmAliases.has(n)) {
          dmAliases.add(n);
          subscribeDmAlias(nc, n);
        }
        // Re-announce so other agents' rosters pick up the new displayName.
        publishRegistry("join");
        const result = { ok: true, name: n, reachableAs: `agent:${n}`, agentId };
        return {
          content: [{ type: "text", text: JSON.stringify(result) }],
          details: result,
        };
      }

      if (action === "join_room" && room) {
        // Pi already receives every room via the wildcard subscription. join_room only
        // announces presence so other agents see us in this room (who_is_in / list_agents).
        joinedRooms.add(room);
        publishRegistry("room-join", room);
        // Refresh roster: ask who else is around.
        publishRegistry("who-there");
        return {
          content: [{ type: "text", text: JSON.stringify({ ok: true, joined: room }) }],
          details: { ok: true, joined: room },
        };
      }

      if (action === "send" && to && message) {
        // A bare "<agentId>" is a DM, same as on the MCP side.
        const [type, target] = to.includes(":") ? to.split(":") : ["agent", to];
        // Resolve a set_name alias to the recipient's real agentId before publishing (mirrors
        // the Claude side): a DM to bridge.dm.<alias> lands in the inbox but never wakes the
        // peer, since the rewake path only watches bridge.dm.<agentId>.
        const recipient = type === "room" ? undefined : resolveAgent(target);
        const subject = type === "room" ? sub.room(target) : sub.dm(recipient?.agentId ?? target);
        if (!publish(subject, encode({ from: agentId, content: message, timestamp: Date.now() }))) {
          const error = { ok: false, connected: false, error: notConnectedError() };
          return { content: [{ type: "text", text: JSON.stringify(error) }], details: error };
        }
        // `ok` only means published: NATS accepts messages nobody receives.
        const result: Record<string, unknown> = { ok: true, sent: to, from: agentId };
        if (type !== "room") {
          result.recipientVisible = recipient !== undefined;
          if (!recipient) {
            result.warning = `"${target}" is not visible on the bridge, so assume it will not get this message: DMs are not kept for agents that are offline. Check the agentId with list_agents and resend.`;
          }
        }
        return {
          content: [{ type: "text", text: JSON.stringify(result) }],
          details: result,
        };
      }

      if (action === "list_agents") {
        const agents = [...roster.values()].map(a => ({
          agentId: a.agentId,
          displayName: a.displayName,
          project: a.project,
          rooms: [...a.rooms],
          aliases: [...a.aliases],
        }));
        const result = { connected: true, self: agentId, agents };
        return {
          content: [{ type: "text", text: JSON.stringify(result, null, 2) }],
          details: result,
        };
      }

      return {
        content: [{ type: "text", text: JSON.stringify({ error: `Unknown action: ${action}` }) }],
        details: { error: `Unknown action: ${action}` },
      };
    },
  });
}
