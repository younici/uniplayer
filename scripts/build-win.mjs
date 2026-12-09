// Builds the Windows installer and portable .exe into app-builds/win/.
// Pass --skip-prepare to skip lint/build, or --portable-only to build only the portable .exe.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";

const args = new Set(process.argv.slice(2));
const skipPrepare = args.has("--skip-prepare");
const portableOnly = args.has("--portable-only");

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

const targets = portableOnly ? ["portable"] : ["nsis", "portable"];
run("npx", [
  "electron-builder",
  "--win",
  ...targets,
  `-c.directories.output=app-builds/win`,
  `-c.nsis.artifactName=uniplayer-setup-${short}.\${ext}`,
  `-c.portable.artifactName=uniplayer-portable-${short}.\${ext}`,
  "--publish",
  "never",
]);

console.log(`\nUniPlayer ${short} (${version}) -> app-builds/win/`);
