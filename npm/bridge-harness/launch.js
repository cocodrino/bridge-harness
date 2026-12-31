import { spawn } from "node:child_process";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";

/** Run a native binary from the platform package npm installed alongside this one. */
export function launch(name) {
  const platform = `${process.platform}-${process.arch}`;
  let root;
  try {
    root = dirname(createRequire(import.meta.url).resolve(`@cocodrino/bridge-harness-${platform}/package.json`));
  } catch {
    console.error(
      `bridge-harness: no binary for ${platform}. Supported: Linux and macOS on x64 or arm64. ` +
        "If yours is one of those, reinstall without --omit=optional.",
    );
    process.exit(1);
  }

  const env = { ...process.env };
  // The MCP server and the rewake hook recognise each other by their parent's pid, which
  // must be Claude Code's, not this launcher's.
  if (name === "bridge-harness-mcp" || name === "bridge-rewake") {
    env.BRIDGE_AGENT_ID ||= `claude-code-${process.ppid}`;
  }

  const child = spawn(join(root, "bin", name), process.argv.slice(2), { stdio: "inherit", env });
  const signals = ["SIGINT", "SIGTERM", "SIGHUP"];
  for (const signal of signals) process.on(signal, () => child.kill(signal));
  child.on("error", (error) => {
    console.error(`bridge-harness: could not start ${name}: ${error.message}`);
    process.exit(1);
  });
  child.on("exit", (code, signal) => {
    if (!signal) process.exit(code);
    for (const s of signals) process.removeAllListeners(s);
    process.kill(process.pid, signal);
  });
}
