import test from "node:test";
import assert from "node:assert/strict";
import { defaultSteamPath, isInsideDir, parseLibraryFolders, parseProjectJson, workshopId } from "./steam-path.ts";

test("workshopId extracts valid id from steam url, steam:// protocol, scheme-less url, and raw numbers", () => {
  assert.equal(workshopId("1234567"), "1234567");
  assert.equal(workshopId("https://steamcommunity.com/sharedfiles/filedetails/?id=293847291"), "293847291");
  assert.equal(workshopId("steamcommunity.com/sharedfiles/filedetails/?id=2938472910&searchtext=neon"), "2938472910");
  assert.equal(workshopId("steam://url/CommunityFilePage/2938472910"), "2938472910");
  assert.equal(workshopId("invalid"), null);
});

test("defaultSteamPath resolves macOS Library path on darwin and Windows path on win32", () => {
  const macPath = defaultSteamPath("darwin", "/Users/tester");
  assert.equal(macPath, "/Users/tester/Library/Application Support/Steam");

  assert.equal(defaultSteamPath("linux", "/home/tester"), "/home/tester/.local/share/Steam");

  const winPath = defaultSteamPath("win32", "");
  assert.equal(winPath, "C:\\Program Files (x86)\\Steam");
});

test("parseLibraryFolders extracts modern and legacy paths from libraryfolders.vdf format", () => {
  const mockVdf = `
    "libraryfolders" {
      "0" {
        "path" "C:\\\\Program Files (x86)\\\\Steam"
      }
      "1" {
        "Path" "D:/SteamLibrary"
      }
      "2" "E:\\\\Games\\\\Steam"
    }
  `;
  const paths = parseLibraryFolders(mockVdf, "win32");
  assert.deepEqual(paths, ["C:\\Program Files (x86)\\Steam", "D:\\SteamLibrary", "E:\\Games\\Steam"]);
});

test("parseProjectJson strips UTF-8 BOM written on Windows", () => {
  const raw = '\uFEFF{"type":"Video","file":"bg.mp4","title":"Neon City"}';
  const parsed = parseProjectJson(raw);
  assert.equal(parsed.type, "Video");
  assert.equal(parsed.file, "bg.mp4");
  assert.equal(parsed.title, "Neon City");
});

test("isInsideDir allows Windows drive-letter casing differences and blocks traversal", () => {
  assert.equal(isInsideDir("c:\\steam\\workshop\\431960\\123", "C:\\steam\\workshop\\431960\\123\\video.mp4", "win32"), true);
  assert.equal(isInsideDir("c:\\steam\\workshop\\431960\\123", "C:\\steam\\workshop\\431960\\123\\sub\\video.mp4", "win32"), true);
  assert.equal(isInsideDir("c:\\steam\\workshop\\431960\\123", "C:\\steam\\workshop\\431960\\evil.mp4", "win32"), false);
  assert.equal(isInsideDir("c:\\steam\\workshop\\431960\\123", "D:\\other\\video.mp4", "win32"), false);
});
