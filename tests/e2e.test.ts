/**
 * End to end: the real binaries and the real Pi extension on a private nats-server.
 *
 *   cargo build && (cd packages/bridge-harness-pi && npm ci) && bun test tests
 *
 * Needs `nats-server` on PATH. Never touches the broker on 4222 or your home directory.
 */
import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { delimiter, join } from "node:path";

const BIN = process.env.BRIDGE_BIN_DIR ?? join(import.meta.dir, "../target/debug");
const PORT = 20000 + (process.pid % 20000);
const PROJECT = "bridge-e2e";
const tmp = mkdtempSync(join(tmpdir(), "bridge-e2e-"));
const env = { ...process.env, BRIDGE_NATS_URL: `nats://bridge:s3cr%40t@127.0.0.1:${PORT}`, BRIDGE_PROJECT: PROJECT };

interface Inbox { from: string; content: string }
interface Roster { connected: boolean; self?: string; agents?: { agentId: string; rooms: string[] }[]; error?: string }
interface Sent { ok: boolean; recipientVisible?: boolean; connected?: boolean; error?: string }

async function eventually<T>(get: () => T | Promise<T>, done: (value: T) => boolean, ms = 10_000): Promise<T> {
  const deadline = Date.now() + ms;
  let value = await get();
  while (!done(value) && Date.now() < deadline) {
    await Bun.sleep(100);
    value = await get();
  }
  return value;
}

function startBroker(password = "s3cr@t") {
  return Bun.spawn(["nats-server", "-js", "-a", "127.0.0.1", "-p", String(PORT), "--user", "bridge", "--pass", password, "-sd", join(tmp, "js")], {
    stdout: "ignore",
    stderr: "ignore",
  });
}

async function brokerReady() {
  const up = await eventually(
    () => Bun.connect({ hostname: "127.0.0.1", port: PORT, socket: { data() {} } }).then((s) => (s.end(), true), () => false),
    Boolean,
  );
  if (!up) throw new Error("nats-server did not start");
}

class Mcp {
  private id = 0;
  private buffer = "";
  private proc;
  private reader;
  constructor(agentId: string) {
    this.proc = Bun.spawn([join(BIN, "bridge-harness-mcp")], {
      env: { ...env, BRIDGE_AGENT_ID: agentId },
      stdin: "pipe",
      stdout: "pipe",
      stderr: "ignore",
    });
    this.reader = this.proc.stdout.pipeThrough(new TextDecoderStream()).getReader();
  }
  async request(method: string, params: unknown) {
    const id = ++this.id;
    this.proc.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    this.proc.stdin.flush();
    for (;;) {
      const end = this.buffer.indexOf("\n");
      if (end < 0) {
        const { value, done } = await this.reader.read();
        if (done) throw new Error("MCP server exited");
        this.buffer += value;
        continue;
      }
      const reply = JSON.parse(this.buffer.slice(0, end));
      this.buffer = this.buffer.slice(end + 1);
      if (reply.id === id) return reply.result;
    }
  }
  async text(name: string, args: Record<string, unknown> = {}): Promise<string> {
    return (await this.request("tools/call", { name, arguments: args })).content[0].text;
  }
  async json<T>(name: string, args: Record<string, unknown> = {}): Promise<T> {
    return JSON.parse(await this.text(name, args));
  }
  async stop() {
    this.proc.kill("SIGKILL");
    await this.proc.exited;
  }
}

/** The extension, loaded the way Pi loads it. */
class Pi {
  readonly delivered: string[] = [];
  private handlers = new Map<string, () => unknown>();
  private tool?: { execute(id: string, params: unknown): Promise<{ content: { text: string }[] }> };
  async start() {
    Object.assign(process.env, { BRIDGE_NATS_URL: env.BRIDGE_NATS_URL, BRIDGE_PROJECT: PROJECT, BRIDGE_AGENT_ID: "e2e-pi" });
    // The module reads BRIDGE_NATS_URL when it loads, so load it now. The query gives us our
    // own copy: test files share modules, and another one may have loaded it already.
    const { default: extension } = await import("../packages/bridge-harness-pi/src/index.ts?e2e");
    extension({
      on: (event: string, handler: () => unknown) => this.handlers.set(event, handler),
      registerTool: (tool: Pi["tool"]) => (this.tool = tool),
      sendMessage: (message: { content: string }, options: { triggerTurn?: boolean }) => {
        if (options.triggerTurn) this.delivered.push(message.content);
      },
    });
    await this.handlers.get("session_start")!();
  }
  async call<T>(action: string, params: Record<string, unknown> = {}): Promise<T> {
    const result = await this.tool!.execute("1", { action, ...params });
    // Tools run inside a turn; until it ends, incoming messages are buffered.
    this.handlers.get("agent_end")!();
    return JSON.parse(result.content[0].text);
  }
  async stop() {
    await this.handlers.get("session_shutdown")?.();
  }
}

afterAll(() => rmSync(tmp, { recursive: true, force: true }));

describe("bridge", () => {
  let broker: Bun.Subprocess;
  let mcp: Mcp;
  const pi = new Pi();

  const roster = () => mcp.json<Roster>("list_agents");
  const inbox = async (content: string) => {
    const seen: Inbox[] = [];
    await eventually(async () => (seen.push(...(await mcp.json<Inbox[]>("read"))), seen), (all) => all.some((m) => m.content === content));
    return seen;
  };

  beforeAll(async () => {
    broker = startBroker();
    await brokerReady();
    mcp = new Mcp("e2e-mcp");
    await mcp.request("initialize", { protocolVersion: "2024-11-05", capabilities: {}, clientInfo: { name: "e2e", version: "0" } });
  }, 20_000);

  afterAll(async () => {
    await pi.stop();
    await mcp.stop();
    broker.kill("SIGKILL");
  });

  test("being alone is not reported as being offline", async () => {
    expect(await roster()).toEqual({ connected: true, self: "e2e-mcp", agents: [] });
  });

  test("peers discover each other and agree on rooms", async () => {
    await pi.start();
    const seen = await eventually(roster, (r) => r.agents!.some((a) => a.agentId === "e2e-pi" && a.rooms.includes(PROJECT)));
    expect(seen.agents!.map((a) => a.agentId)).toEqual(["e2e-pi"]);
    expect(seen.agents![0].rooms).toContain(PROJECT);
    const back = await eventually(() => pi.call<Roster>("list_agents"), (r) => r.agents!.length > 0);
    expect(back.agents!.map((a) => a.agentId)).toEqual(["e2e-mcp"]);
  }, 20_000);

  test("a DM wakes Pi, and Pi's reply reaches the MCP inbox", async () => {
    expect(await mcp.json<Sent>("send", { to: "agent:e2e-pi", message: "ping" })).toMatchObject({ ok: true, recipientVisible: true });
    await eventually(() => pi.delivered, (d) => d.some((m) => m.includes("ping")));
    expect(pi.delivered.filter((m) => m.includes("ping"))).toHaveLength(1);

    expect(await pi.call<Sent>("send", { to: "e2e-mcp", message: "pong" })).toMatchObject({ ok: true, recipientVisible: true });
    expect((await inbox("pong")).filter((m) => m.content === "pong")).toEqual([expect.objectContaining({ from: "e2e-pi" })]);
  }, 20_000);

  test("rooms and set_name aliases deliver", async () => {
    await pi.call("send", { to: `room:${PROJECT}`, message: "to-room" });
    expect((await inbox("to-room")).map((m) => m.content)).toContain("to-room");

    await mcp.text("set_name", { name: "reviewer" });
    await eventually(() => pi.call<Sent>("send", { to: "agent:reviewer", message: "to-alias" }), (r) => r.recipientVisible === true);
    expect((await inbox("to-alias")).map((m) => m.content)).toContain("to-alias");
  }, 20_000);

  test("the CLI lists everyone who is online", async () => {
    // Not spawnSync: Pi lives in this process and has to answer the roll call.
    const cli = Bun.spawn([join(BIN, "bridge-harness"), "agents"], { env, stdout: "pipe" });
    expect(await new Response(cli.stdout).text()).toMatch(/^e2e-mcp .*\n^e2e-pi /m);
    expect(await cli.exited).toBe(0);
  });

  test("a DM to nobody says so", async () => {
    expect(await mcp.json<Sent>("send", { to: "agent:ghost", message: "x" })).toMatchObject({ ok: true, recipientVisible: false });
    expect(await pi.call<Sent>("send", { to: "agent:ghost", message: "x" })).toMatchObject({ ok: true, recipientVisible: false });
  });

  describe("rewake hook", () => {
    const start = () => Bun.spawn([join(BIN, "bridge-rewake")], { env: { ...env, BRIDGE_AGENT_ID: "e2e-mcp" }, stdout: "pipe", stderr: "inherit" });
    // Real time throughout: these are separate processes with nothing to signal readiness.
    const outcome = async (hook: Bun.Subprocess<"ignore", "pipe", "ignore">, ms: number) => {
      const code = await Promise.race([hook.exited, Bun.sleep(ms).then(() => "waiting" as const)]);
      if (code === "waiting") {
        hook.kill("SIGKILL");
        await hook.exited;
        return code;
      }
      return { code, message: JSON.parse(await new Response(hook.stdout).text()).systemMessage as string };
    };
    const send = (message: string) => pi.call("send", { to: "agent:e2e-mcp", message });

    test("wakes on a DM", async () => {
      const hook = start();
      await Bun.sleep(1_000);
      await send("wake up");
      expect(await outcome(hook, 5_000)).toEqual({ code: 2, message: "[Bridge] Mensaje de e2e-pi: wake up" });
    }, 20_000);

    test("collapses what it missed into one wake, and does not repeat it", async () => {
      await send("one");
      await send("two");
      await send("three");
      expect(await outcome(start(), 5_000)).toEqual({ code: 2, message: expect.stringContaining("3 mensajes nuevos") });
      expect(await outcome(start(), 2_500)).toBe("waiting");
    }, 20_000);
  });

  test("an outage is reported as such, and both sides recover", async () => {
    broker.kill("SIGKILL");
    await broker.exited;
    for (const list of [roster, () => pi.call<Roster>("list_agents")]) {
      const down = await eventually(list, (r) => !r.connected);
      expect(down).toEqual({ connected: false, error: expect.any(String) });
    }
    expect(await mcp.json<Sent>("send", { to: "agent:e2e-pi", message: "x" })).toMatchObject({ ok: false, connected: false });
    expect(await pi.call<Sent>("send", { to: "agent:e2e-mcp", message: "x" })).toMatchObject({ ok: false, connected: false });

    broker = startBroker();
    await brokerReady();
    expect((await eventually(roster, (r) => r.connected && r.agents!.length > 0)).agents!.map((a) => a.agentId)).toEqual(["e2e-pi"]);
    const back = await eventually(() => pi.call<Roster>("list_agents"), (r) => r.connected && r.agents!.length > 0);
    expect(back.agents!.map((a) => a.agentId)).toEqual(["e2e-mcp"]);
  }, 40_000);

  test("Pi survives NATS closing the connection for good, and says to restart", async () => {
    broker.kill("SIGKILL");
    await broker.exited;
    // nats.js stops retrying when the server keeps rejecting its credentials.
    broker = startBroker("changed");
    await brokerReady();
    const send = () => pi.call<Sent>("send", { to: "agent:e2e-mcp", message: "x" });
    expect(await eventually(send, (r) => r.error?.includes("restart") ?? false, 20_000)).toEqual({
      ok: false,
      connected: false,
      error: expect.stringContaining("restart this session"),
    });
    await pi.stop();
  }, 40_000);
});

describe("setup", () => {
  const OLD = "/usr/lib/node_modules/@cocodrino/bridge-harness";
  let count = 0;

  /** A home directory with a stub `claude`, so nothing real is touched. */
  function home(files: Record<string, string> = {}) {
    const dir = join(tmp, `home-${count++}`);
    mkdirSync(join(dir, "bin"), { recursive: true });
    mkdirSync(join(dir, ".claude"));
    writeFileSync(join(dir, "bin/claude"), "#!/bin/sh\n");
    chmodSync(join(dir, "bin/claude"), 0o755);
    for (const [name, text] of Object.entries(files)) writeFileSync(join(dir, name), text);
    const run = () => {
      const r = Bun.spawnSync([join(BIN, "bridge-harness-setup")], {
        env: { ...process.env, HOME: dir, PATH: join(dir, "bin") + delimiter + process.env.PATH },
        cwd: dir,
        stdin: "ignore",
      });
      return { code: r.exitCode, out: r.stdout.toString() };
    };
    const text = (name: string) => readFileSync(join(dir, name), "utf8");
    return { dir, run, text, json: (name: string) => JSON.parse(text(name)) };
  }

  test("registers everything from scratch, and a second run changes nothing", () => {
    const h = home();
    expect(h.run().code).toBe(0);
    expect(h.json(".claude.json").mcpServers["bridge-harness"].command).toBe(join(BIN, "bridge-harness-mcp"));
    expect(h.json(".claude/settings.json").hooks.Stop[0].hooks[0]).toMatchObject({ command: join(BIN, "bridge-rewake"), asyncRewake: true });
    expect(h.text(".claude/skills/agent-bridge/SKILL.md")).toContain("name: agent-bridge");

    const files = [".claude.json", ".claude/settings.json", ".claude/skills/agent-bridge/SKILL.md"];
    const before = files.map(h.text);
    expect(h.run().code).toBe(0);
    expect(files.map(h.text)).toEqual(before);
  });

  test("moves a TypeScript install over without disturbing the rest", () => {
    const h = home({
      ".claude.json": JSON.stringify({
        zeta: 1,
        mcpServers: { "bridge-harness": { command: "node", args: [`${OLD}/dist/mcp-server/index.js`], env: { BRIDGE_PROJECT: "x" } } },
        alpha: { b: 1, a: 2 },
      }),
      "real-settings.json": JSON.stringify({
        hooks: { Stop: [{ hooks: [{ type: "command", command: "echo done" }, { type: "command", command: `node ${OLD}/hooks/bridge-rewake.js`, asyncRewake: true }] }] },
      }),
    });
    chmodSync(join(h.dir, ".claude.json"), 0o600);
    symlinkSync("../real-settings.json", join(h.dir, ".claude/settings.json"));
    mkdirSync(join(h.dir, ".claude/skills/agent-bridge"), { recursive: true });
    writeFileSync(join(h.dir, ".claude/skills/agent-bridge/SKILL.md"), '---\nversion: "4"\n---\nold');

    expect(h.run().code).toBe(0);
    const config = h.json(".claude.json");
    expect(Object.keys(config)).toEqual(["zeta", "mcpServers", "alpha"]);
    expect(Object.keys(config.alpha)).toEqual(["b", "a"]);
    expect(config.mcpServers["bridge-harness"]).toEqual({ command: join(BIN, "bridge-harness-mcp"), args: [], env: { BRIDGE_PROJECT: "x" } });
    expect(statSync(join(h.dir, ".claude.json")).mode & 0o777).toBe(0o600);
    // Dotfile managers symlink this one: the target must be updated, not the link replaced.
    expect(h.json("real-settings.json").hooks.Stop[0].hooks.map((x: { command: string }) => x.command)).toEqual(["echo done", join(BIN, "bridge-rewake")]);
    expect(h.text(".claude/skills/agent-bridge/SKILL.md.bak")).toContain("old");
    expect(h.text(".claude/skills/agent-bridge/SKILL.md")).not.toContain('version: "4"');
  });

  test.each([".claude.json", ".claude/settings.json"])("stops without writing anything when %s is broken", (broken) => {
    const h = home({ ".claude.json": '{"a":1}', ".claude/settings.json": '{"b":1}', [broken]: '{"mine": 1,}' });
    const { code, out } = h.run();
    expect(code).toBe(1);
    expect(out).toContain("not valid JSON");
    expect(h.text(broken)).toBe('{"mine": 1,}');
    expect(h.text(broken === ".claude.json" ? ".claude/settings.json" : ".claude.json")).toBe(broken === ".claude.json" ? '{"b":1}' : '{"a":1}');
  });
});
