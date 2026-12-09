// Builds macOS .dmg and .zip (Apple Silicon and Intel) into app-builds/mac/.
// Requires macOS for .dmg; pass --force on another OS to attempt .zip only, or --skip-prepare to skip lint/build.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";

const args = new Set(process.argv.slice(2));
const skipPrepare = args.has("--skip-prepare");
const force = args.has("--force");

if (process.platform !== "darwin" && !force) {
  console.error("macOS .dmg builds require macOS. Run on macOS, or pass --force to attempt .zip only.");
  process.exit(1);
}

const { version } = JSON.parse(readFileSync("package.json", "utf8"));
const [major, minor = "0", patch = "0"] = version.split(".");
const short = `v${major}${patch !== "0" ? `.${minor}.${patch}` : minor !== "0" ? `.${minor}` : ""}`;

const run = (cmd, cmdArgs) => {
  const r = spawnSync(cmd, cmdArgs, { stdio: "inherit", shell: process.platform === "win32" });
  if (r.status !== 0) process.exit(r.status ?? 1);
};

if (!skipPrepare) {
  run("npm", ["run", "lint", "--", "--ignore-pattern", "promo-video/**"]);
  run("npm", ["run", "build"]);
}

const targets = process.platform === "darwin" ? ["dmg", "zip"] : ["zip"];
run("npx", [
  "electron-builder",
  "--mac",
  ...targets,
  "--arm64",
  "--x64",
  `-c.directories.output=app-builds/mac`,
  `-c.mac.artifactName=uniplayer-${short}-\${arch}.\${ext}`,
  "--publish",
  "never",
]);

console.log(`\nUniPlayer ${short} (${version}) -> app-builds/mac/`);
