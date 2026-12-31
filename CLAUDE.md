# bridge-harness — Project Instructions

## Versioning (MANDATORY)

- **Before every commit**, bump the version. All of these MUST match (`npm/stage.mjs`
  refuses to package otherwise):
  - `Cargo.toml` — `workspace.package.version`; run `cargo check` to update `Cargo.lock`
  - `npm/bridge-harness/package.json` — `version` and all four `optionalDependencies`
  - `packages/bridge-harness-pi/package.json`
- Bump the patch level by default during `0.x`.

## Checks

- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo build && bun test tests` (needs `nats-server`)

## Release

1. Update `CHANGELOG.md`, merge to `main`, then tag: `git tag vX.Y.Z && git push origin vX.Y.Z`.
2. CI builds the binaries and drafts a GitHub release with six `.tgz` files.
3. Download them and publish with `npm publish <file> --otp=<code>`: the four platform
   packages first, then `bridge-harness`, then `bridge-harness-pi`. In any other order,
   people installing in between get no binary.
4. Publish the draft release.

The Pi extension ships `src/` directly; there is no build step.

## Architecture notes

- `project` = the NATS namespace, derived from the git worktree root (or `BRIDGE_PROJECT`).
  Everything keys off it: subjects, registry, presence, and the default lobby room.
- Both agents auto-join the room named after the project. `use_bridge` switches the
  namespace at runtime.
- Running MCP/extension processes hold code in memory — rebuilding or
  republishing only affects **newly started** processes. Restart sessions to pick up changes.
