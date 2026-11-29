import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join, resolve } from "node:path";

const [checkout] = process.argv.slice(2);
if (!checkout) throw new Error("Usage: prepare-reference.mjs <upstream checkout>");
const cwd = resolve(checkout);
const require = createRequire(join(cwd,"package.json"));
const manifest = JSON.parse(readFileSync(join(cwd,"package.json"),"utf8"));
if (!/^pnpm@\d+\.\d+\.\d+$/.test(manifest.packageManager) || manifest.name !== "zigbee-herdsman-converters")
  throw new Error("Upstream package manager or package identity is unsupported");
const git = args => execFileSync("git",args,{cwd,encoding:"utf8"}).trim();
if (git(["status","--porcelain","--untracked-files=no"])) throw new Error("Upstream tracked files are modified");
const commit = git(["rev-parse","HEAD"]);
execFileSync("corepack",["pnpm","install","--frozen-lockfile","--ignore-scripts"],{cwd,stdio:"inherit"});
execFileSync("corepack",["pnpm","run","build"],{cwd,stdio:"inherit"});
if (git(["status","--porcelain","--untracked-files=no"]) || git(["rev-parse","HEAD"]) !== commit)
  throw new Error("Upstream source changed during build");
writeFileSync(join(cwd,"dist/zhub-reference.json"), JSON.stringify({
  commit, converter:manifest.version, herdsman:require("zigbee-herdsman/package.json").version,
})+"\n");
