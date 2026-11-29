import { readFileSync, readdirSync, mkdirSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { execFileSync } from "node:child_process";
import { pathToFileURL } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { createHash } from "node:crypto";
import assert from "node:assert/strict";
import { convertTuyaDefinition, importProfiles, ts } from "../tuya-catalog/import.mjs";
import { literal, property, standardFeatures } from "./standard.mjs";
import { pack } from "./pack.mjs";

const key = ({model, manufacturer}) => JSON.stringify([model, manufacturer ?? null]);
const scalar = value => typeof value === "string" && value.length > 0;

function identities(node) {
  const fingerprints = property(node, "fingerprint");
  const models = property(node, "zigbeeModel");
  const results = [];
  if (fingerprints && ts.isCallExpression(fingerprints) && fingerprints.expression.getText() === "tuya.fingerprint") {
    const [model, manufacturers] = fingerprints.arguments.map(literal);
    if (!scalar(model) || !Array.isArray(manufacturers) || !manufacturers.every(scalar) || fingerprints.arguments.length !== 2)
      throw new Error("nonliteral Tuya fingerprint");
    results.push(...manufacturers.map(manufacturer => ({ model, manufacturer })));
  } else if (fingerprints) {
    const values = literal(fingerprints);
    if (!Array.isArray(values)) throw new Error("nonliteral fingerprints");
    for (const value of values) {
      if (!scalar(value?.modelID) || (value.manufacturerName !== undefined && !scalar(value.manufacturerName))
          || Object.keys(value).some(key => !["modelID", "manufacturerName"].includes(key))) {
        throw new Error("fingerprint requires endpoint or other device matching");
      }
      results.push({ model: value.modelID, manufacturer: value.manufacturerName });
    }
  }
  if (models) {
    const values = literal(models);
    if (!Array.isArray(values) || !values.every(scalar)) throw new Error("nonliteral zigbeeModel");
    results.push(...values.map(model => ({ model })));
  }
  if (!results.length) throw new Error("no literal device identities");
  return results;
}

export function compile(sources, manual) {
  const reserved = new Set(manual.map(key));
  const rows = [], candidates = new Map();
  for (const { path, text } of sources) {
    const parsed = ts.createSourceFile(path, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
    if (parsed.parseDiagnostics.length) throw new Error(`TypeScript parse error: ${path}`);
    const modernAliases = new Set(parsed.statements.flatMap(statement => {
      if (!ts.isImportDeclaration(statement) || !/modernExtend$/.test(statement.moduleSpecifier.text)) return [];
      const bindings = statement.importClause?.namedBindings;
      return bindings && ts.isNamespaceImport(bindings) ? [bindings.name.text] : [];
    }));
    function visit(node) {
      if (ts.isObjectLiteralExpression(node) && property(node, "model") && property(node, "vendor")
        && (property(node, "extend") || property(node, "exposes") || property(node, "zigbeeModel") || property(node, "fingerprint"))) {
        const label = property(node, "model").getText().slice(0, 100);
        let selected;
        try { selected = identities(node); }
        catch (error) {
          rows.push({ path, label, status: "Unsupported", reason: error.message });
          return;
        }
        for (const identity of selected) {
          const row = { path, label, ...identity };
          rows.push(row);
          const id = key(identity);
          if (reserved.has(id)) {
            Object.assign(row, { status: "Partially supported", reason: "Existing profile preserved; upstream behavior not reclassified" });
            continue;
          }
          const group = candidates.get(id) ?? [];
          group.push({row, node, modernAliases});
          candidates.set(id, group);
        }
        return;
      }
      ts.forEachChild(node, visit);
    }
    visit(parsed);
  }
  const profiles = [];
  for (const group of candidates.values()) {
    if (group.length !== 1) {
      for (const {row} of group) Object.assign(row, {status: "Unsupported", reason: "Duplicate fingerprint in upstream definitions"});
      continue;
    }
    const [{row, node, modernAliases}] = group;
    try {
      const f = property(node, "fingerprint");
      const tuya = f && ts.isCallExpression(f) && f.expression.getText() === "tuya.fingerprint";
      const profile = tuya
        ? convertTuyaDefinition(node, row.manufacturer, row.model)
        : {
            model: row.model, manufacturer: row.manufacturer,
            vendor: literal(property(node, "vendor")), name: literal(property(node, "model")),
            description: literal(property(node, "description")), card: "sensor",
            features: standardFeatures(node, modernAliases),
          };
      if (![profile.vendor ?? "Tuya", profile.name, profile.description].every(scalar)) throw new Error("invalid profile metadata");
      profiles.push(profile);
      row.status = "Fully supported";
    } catch (error) {
      const custom = ["configure", "onEvent", "fromZigbee", "toZigbee", "endpoint"].some(name => {
        const value = property(node, name);
        if (node.properties.some(prop => ts.isMethodDeclaration(prop) && prop.name.getText() === name)) return true;
        return value && (!ts.isArrayLiteralExpression(value) || value.elements.length > 0);
      });
      const hasData = property(node, "exposes") || property(node, "extend") || property(node, "meta");
      row.status = custom ? "Requires native Rust implementation" : hasData ? "Partially supported" : "Unsupported";
      row.reason = error.message;
    }
  }
  return {profiles, definitions: rows};
}

export function verifyReference(source) {
  const here = new URL("../..", import.meta.url);
  const read = path => JSON.parse(readFileSync(new URL(path, here), "utf8"));
  let catalog = read("profiles/examples.json");
  for (const batch of ["selection", "second-batch", "relay-batch", "sensor-batch", "radar-batch",
      "environment-batch", "relay-extension-batch", "relay-settings-batch"]) {
    catalog = importProfiles(source, catalog, read(`tools/tuya-catalog/${batch}.json`).manufacturer_ids);
  }
  assert.equal(catalog.profiles.length, 92);
  assert.deepEqual(catalog, read("profiles/catalog.json"));
}

function sourceFiles(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap(entry => {
    const path = join(dir, entry.name);
    return entry.isDirectory() ? sourceFiles(path) : entry.isFile() && entry.name.endsWith(".ts") ? [path] : [];
  }).sort();
}

export function catalogChanges(profiles, previous) {
  const before = new Map(previous.map(profile => [key(profile), profile]));
  const describe = ({model, manufacturer, name}) => ({model, manufacturer, name});
  const changes = {added: [], changed: [], removed: []};
  for (const profile of profiles) {
    const prior = before.get(key(profile));
    if (!prior) changes.added.push(describe(profile));
    else if (!isDeepStrictEqual(prior, JSON.parse(JSON.stringify(profile)))) changes.changed.push(describe(profile));
    before.delete(key(profile));
  }
  changes.removed = [...before.values()].map(describe);
  return changes;
}

function main([action, ...args]) {
  if (action === "verify-reference" && args[0]) return verifyReference(readFileSync(args[0], "utf8"));
  if (action !== "build" || args.length < 2 || args.length > 3) throw new Error("usage: compiler.mjs build <upstream checkout> <output directory> [previous catalog.json] | verify-reference <pinned tuya.ts>");
  const [checkout, output, previousPath] = args;
  const revision = execFileSync("git", ["-C", checkout, "rev-parse", "HEAD"], {encoding: "utf8"}).trim();
  if (!/^[a-f0-9]{40}$/.test(revision)) throw new Error("invalid upstream revision");
  const {license} = JSON.parse(readFileSync(join(checkout, "package.json"), "utf8"));
  if (license !== "MIT") throw new Error(`upstream license requires review: ${license}`);
  const metadata = {version: `1-${revision.slice(0, 12)}`, source_commit: revision, license};
  const manual = ["catalog", "default", "sonoff"].map(name =>
    JSON.parse(readFileSync(new URL(`../../profiles/${name}.json`, import.meta.url), "utf8")).profiles);
  const sources = sourceFiles(join(checkout, "src/devices")).map(path =>
    ({path: relative(checkout, path), text: readFileSync(path, "utf8")}));
  const result = compile(sources, manual.flat());
  const profiles = [...manual[0], ...result.profiles];
  const binary = pack(profiles, metadata);
  mkdirSync(output, {recursive: true});
  writeFileSync(join(output, "device-catalog.zpc"), binary);
  writeFileSync(join(output, "device-catalog.zpc.sha256"), `${createHash("sha256").update(binary).digest("hex")}  device-catalog.zpc\n`);
  writeFileSync(join(output, "catalog.json"), JSON.stringify({version: 1, profiles}, null, 2) + "\n");
  const previous = previousPath ? JSON.parse(readFileSync(previousPath, "utf8")) : undefined;
  if (previous && (previous.version !== 1 || !Array.isArray(previous.profiles))) throw new Error("invalid previous catalog");
  const report = {metadata, profiles: profiles.length, generated: result.profiles.length,
    changes: catalogChanges(profiles, previous?.profiles ?? manual[0]), definitions: result.definitions};
  writeFileSync(join(output, "report.json"), JSON.stringify(report, null, 2) + "\n");
  writeFileSync(join(output, "LICENSE.upstream"), readFileSync(join(checkout, "LICENSE")));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { main(process.argv.slice(2)); }
  catch (error) { console.error(error); process.exitCode = 1; }
}
