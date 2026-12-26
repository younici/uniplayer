// Runs lint and build once, then builds all supported desktop targets for this host into app-builds/.
import { spawnSync } from "node:child_process";
import { existsSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";

const run = (cmd, args) =>
  spawnSync(cmd, args, { stdio: "inherit", shell: process.platform === "win32" });

for (const step of [["npm", ["run", "lint"]], ["npm", ["run", "build"]]]) {
  const r = run(step[0], step[1]);
  if (r.status !== 0) process.exit(r.status ?? 1);
}

const targets = [
  { name: "Windows", dir: "app-builds/win", script: "scripts/build-win.mjs", supported: process.platform === "win32" },
  { name: "macOS", dir: "app-builds/mac", script: "scripts/build-mac.mjs", supported: process.platform === "darwin" },
  { name: "Linux", dir: "app-builds/linux", script: "scripts/build-linux.mjs", supported: process.platform === "linux" },
];

const results = [];
let failed = false;

for (const t of targets) {
  if (!t.supported) {
    results.push({ target: t.name, status: "skipped (host OS)" });
    continue;
  }
  const r = run("node", [t.script, "--skip-prepare"]);
  if (r.status === 0) {
    results.push({ target: t.name, status: "ok" });
  } else {
    results.push({ target: t.name, status: "failed" });
    failed = true;
  }
}

console.log("\nBuild summary:");
for (const r of results) console.log(`  ${r.target}: ${r.status}`);

for (const t of targets) {
  if (!existsSync(t.dir)) continue;
  const files = readdirSync(t.dir)
    .filter((f) => statSync(join(t.dir, f)).isFile())
    .sort();
  if (files.length > 0) {
    console.log(`\nArtifacts in ${t.dir}/:`);
    for (const f of files) {
      const mb = (statSync(join(t.dir, f)).size / (1024 * 1024)).toFixed(1);
      console.log(`  ${f} (${mb} MB)`);
    }
  }
}

if (failed) process.exit(1);
