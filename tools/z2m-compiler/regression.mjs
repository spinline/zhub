import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";

function canonical(value) {
  if (Array.isArray(value)) return value.map(canonical);
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(Object.keys(value).sort().map(key => [key, canonical(value[key])]));
  }
  return value;
}

export function profileDigests(catalog) {
  assert(catalog?.version === 1 && Array.isArray(catalog.profiles), "invalid catalog");
  const profiles = new Map();
  for (const profile of catalog.profiles) {
    assert(typeof profile.model === "string" && profile.model.length > 0, "missing profile model");
    assert(profile.manufacturer === undefined || typeof profile.manufacturer === "string", "invalid manufacturer");
    const id = JSON.stringify([profile.model, profile.manufacturer ?? null]);
    assert(!profiles.has(id), `duplicate fingerprint ${id}`);
    profiles.set(id, createHash("sha256").update(JSON.stringify(canonical(profile))).digest("hex"));
  }
  return Object.fromEntries([...profiles.keys()].sort().map(id => [id, profiles.get(id)]));
}

export function verifyRegression(baseline, catalog) {
  assert(baseline?.version === 1 && /^[0-9a-f]{40}$/.test(baseline.upstream) &&
    Number.isInteger(baseline.count) && baseline.count > 0 &&
    Object.keys(baseline.profiles ?? {}).length === baseline.count, "invalid regression baseline");
  const current = profileDigests(catalog);
  const removed = [], changed = [];
  for (const [id, digest] of Object.entries(baseline.profiles)) {
    assert(/^[0-9a-f]{64}$/.test(digest), `invalid baseline digest for ${id}`);
    if (!Object.hasOwn(current, id)) removed.push(id);
    else if (current[id] !== digest) changed.push(id);
  }
  return {protected:baseline.count, removed, changed};
}

function main([action, ...args]) {
  const read = path => JSON.parse(readFileSync(path, "utf8"));
  if (action === "record" && args.length === 3) {
    const [upstream, catalog, target] = args;
    assert(/^[0-9a-f]{40}$/.test(upstream), "invalid upstream revision");
    const profiles = profileDigests(read(catalog));
    writeFileSync(target, JSON.stringify({version:1, upstream, count:Object.keys(profiles).length, profiles}, null, 2) + "\n");
    return;
  }
  if (action !== "verify" || args.length !== 2) {
    throw new Error("usage: regression.mjs verify <baseline.json> <catalog.json> | record <upstream revision> <catalog.json> <baseline.json>");
  }
  const result = verifyRegression(read(args[0]), read(args[1]));
  for (const id of result.removed) console.error(`Missing ${id}`);
  for (const id of result.changed) console.error(`Changed ${id}`);
  if (result.removed.length || result.changed.length) throw new Error("catalog profile regression");
  console.log(`${result.protected} protected profiles matched`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { main(process.argv.slice(2)); }
  catch (error) { console.error(error.message); process.exitCode = 1; }
}
