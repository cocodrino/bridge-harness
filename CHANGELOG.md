# Changelog

## 0.4.1

### Fixed

- Pi no longer crashes with `CONNECTION_CLOSED` when NATS closes the connection for good,
  for example because its password changed. The bridge tool now says that the session has to
  be restarted. Thanks to @ai-janitor
  ([#10](https://github.com/cocodrino/bridge-harness/pull/10)).

## 0.4.0

bridge-harness is now written in Rust. It ships as native binaries for Linux and macOS
(x64 and arm64), installed the same way as before. The Pi / oh-my-pi extension is still
TypeScript, because that is what those hosts load. The previous version lives on the
[`typescript`](https://github.com/cocodrino/bridge-harness/tree/typescript) branch.

### Upgrading

```bash
npm install -g @cocodrino/bridge-harness@latest
bridge-harness-setup
```

Setup moves your existing Claude Code registration to the new binaries. Restart your
agents afterwards: running sessions keep the version they started with.

### Changed

- `list_agents` returns `{ connected, self, agents }` instead of a bare array, so being
  alone and being disconnected no longer look the same.
- `send` reports `recipientVisible` for DMs, and fails when the bridge is disconnected
  instead of claiming success.
- The NATS server that bridge-harness starts by itself only accepts connections from this
  machine. It used to listen on every network interface without authentication. To connect
  several machines, run your own server: see "Remote agents" in the README.
- `bridge-harness agents` asks who is online instead of waiting for a heartbeat, and
  `bridge-harness read --watch` shows up as an agent while it is open.
- `spawn_agent` on Pi / oh-my-pi needs the `bridge-harness` command on PATH.
- The package no longer exports a JavaScript API (`/shared`, `/nats-manager`).

### Fixed

- Setup registers the MCP server for all your projects. It used to cover only the
  directory it was run from.
- Setup stops when a Claude Code config file is not valid JSON, instead of replacing it.
- With `BRIDGE_NATS_URL` pointing elsewhere, no local NATS server is needed or started, and
  the command-line tool connects to that server instead of insisting on a local one.
- The Claude Code side honours `BRIDGE_NATS_URL`. 0.3.16 ignored it.
- `BRIDGE_NATS_URL` accepts a user and password: `nats://user:password@host:4222`.
- On Pi, sending to an agentId without the `agent:` prefix works.
- After an outage, Pi no longer lists agents that left in the meantime.
- The documentation said DMs are kept for agents that are offline. They are not.
