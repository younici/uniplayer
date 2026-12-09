// Builds Linux x64 AppImage and .deb packages into app-builds/linux/.
// Pass --skip-prepare to skip lint/build.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";

const skipPrepare = process.argv.slice(2).includes("--skip-prepare");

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

run("npx", [
  "electron-builder",
  "--linux",
  "AppImage",
  "deb",
  "--x64",
  `-c.directories.output=app-builds/linux`,
  `-c.appImage.artifactName=uniplayer-${short}-x86_64.\${ext}`,
  `-c.deb.artifactName=uniplayer-${short}-amd64.\${ext}`,
  "--publish",
  "never",
]);

console.log(`\nUniPlayer ${short} (${version}) -> app-builds/linux/`);
