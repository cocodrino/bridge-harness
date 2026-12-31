// Stage npm packages under npm/dist/, ready for `npm pack`.
//   node npm/stage.mjs                         the main package
//   node npm/stage.mjs linux-x64 <binary dir>  one platform package
import { chmodSync, copyFileSync, cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dirname, "..");
const read = (path) => readFileSync(join(root, path), "utf8");
const main = JSON.parse(read("npm/bridge-harness/package.json"));

// Everything is released in lockstep; a mismatch would install the wrong binaries.
const versions = {
  "Cargo.toml": read("Cargo.toml").match(/^version = "(.+)"/m)[1],
  "npm/bridge-harness/package.json": main.version,
  "packages/bridge-harness-pi/package.json": JSON.parse(read("packages/bridge-harness-pi/package.json")).version,
  ...main.optionalDependencies,
};
if (new Set(Object.values(versions)).size !== 1) {
  console.error("Versions must all match:", versions);
  process.exit(1);
}

const [platform, binaries] = process.argv.slice(2);
const out = join(root, "npm/dist", platform ? `bridge-harness-${platform}` : "bridge-harness");
rmSync(out, { recursive: true, force: true });

if (platform) {
  const name = `${main.name}-${platform}`;
  if (!(name in main.optionalDependencies)) throw new Error(`unknown platform ${platform}`);
  const [os, cpu] = platform.split("-");
  mkdirSync(join(out, "bin"), { recursive: true });
  for (const bin of ["bridge-harness", "bridge-harness-mcp", "bridge-harness-setup", "bridge-harness-skills", "bridge-rewake"]) {
    copyFileSync(join(binaries, bin), join(out, "bin", bin));
    chmodSync(join(out, "bin", bin), 0o755);
  }
  const { version, author, license, homepage, publishConfig } = main;
  const repository = { type: "git", url: main.repository.url };
  const manifest = {
    name, version, description: `bridge-harness binaries for ${platform}`,
    author, license, repository, homepage, os: [os], cpu: [cpu], files: ["bin/"], publishConfig,
  };
  writeFileSync(join(out, "package.json"), JSON.stringify(manifest, null, 2) + "\n");
  writeFileSync(join(out, "README.md"), `Binaries for [${main.name}](https://www.npmjs.com/package/${main.name}). Install that package instead.\n`);
} else {
  cpSync(join(root, "npm/bridge-harness"), out, { recursive: true });
  copyFileSync(join(root, "README.md"), join(out, "README.md"));
}
copyFileSync(join(root, "LICENSE"), join(out, "LICENSE"));
console.log(out);
