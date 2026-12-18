import { readFileSync, readdirSync, mkdirSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";
import { execFileSync } from "node:child_process";
import { pathToFileURL } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { createHash } from "node:crypto";
import assert from "node:assert/strict";
import { convertTuyaDefinition, importProfiles, ts } from "../tuya-catalog/import.mjs";
import { legacySensorProfile, property, standardProfile } from "./standard.mjs";
import { sourceConstants, staticResolver } from "./static.mjs";
import { vendorZcl } from "./vendor-zcl.mjs";
import { pack } from "./pack.mjs";
import { catalogAudit } from "./audit.mjs";
import { profileDigests } from "./regression.mjs";

const key = ({model, manufacturer}) => JSON.stringify([model, manufacturer ?? null]);
const scalar = value => typeof value === "string" && value.length > 0;

const tuyaCall = node => node && ts.isCallExpression(node) && node.expression.getText()==="tuya.fingerprint" &&
  !node.questionDotToken;
const tuyaSpread = node => node && ts.isArrayLiteralExpression(node) && node.elements.some(e=>
  ts.isSpreadElement(e) && tuyaCall(e.expression));

function identities(node, value) {
  const fingerprints = property(node, "fingerprint");
  const models = property(node, "zigbeeModel");
  const results = [];
  function appendTuya(fingerprints) {
    const [model, manufacturers] = fingerprints.arguments.map(item => value(item));
    if (!scalar(model) || !Array.isArray(manufacturers) || !manufacturers.length || !manufacturers.every(scalar) || fingerprints.arguments.length !== 2)
      throw new Error("nonliteral Tuya fingerprint");
    results.push(...manufacturers.map(manufacturer => ({ model, manufacturer })));
  }
  if (tuyaCall(fingerprints)) appendTuya(fingerprints);
  else if (tuyaSpread(fingerprints)) {
    for (const entry of fingerprints.elements) {
      if (!ts.isSpreadElement(entry) || !tuyaCall(entry.expression)) throw new Error("mixed fingerprint array");
      appendTuya(entry.expression);
    }
  } else if (fingerprints) {
    const values = value(fingerprints);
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
    const values = value(models);
    if (!Array.isArray(values) || !values.every(scalar)) throw new Error("nonliteral zigbeeModel");
    results.push(...values.map(model => ({ model })));
  }
  if (!results.length) throw new Error("no literal device identities");
  return results;
}

function displayIdentity(node, row, value) {
  const base = {
    vendor: value(property(node, "vendor")), name: value(property(node, "model")),
    description: value(property(node, "description")),
  };
  const labels = property(node,"whiteLabel");
  if (!labels) return base;
  const entries = value(labels);
  if (!Array.isArray(entries)) throw new Error("unsupported whiteLabel declaration");
  let selected;
  for (const label of entries) {
    if (!label || !scalar(label.model) || Object.keys(label).some(key=>!["model","vendor","description","fingerprint"].includes(key)) ||
      [label.vendor,label.description].some(field=>field !== undefined && !scalar(field))) {
      throw new Error("unsupported whiteLabel metadata");
    }
    if (label.fingerprint === undefined) continue; // Documentation alias, never a Zigbee match.
    if (!Array.isArray(label.fingerprint) || !label.fingerprint.length)
      throw new Error("unsupported whiteLabel fingerprint");
    for (const f of label.fingerprint) {
      if (!f || !scalar(f.modelID) || Object.keys(f).some(key=>!["modelID","manufacturerName"].includes(key)) ||
        f.manufacturerName !== undefined && !scalar(f.manufacturerName))
        throw new Error("whiteLabel requires additional fingerprint fields");
      if (f.modelID !== row.model) continue;
      if (f.manufacturerName !== undefined && row.manufacturer === undefined)
        throw new Error("whiteLabel would split a model-only fingerprint");
      if (f.manufacturerName === undefined || f.manufacturerName === row.manufacturer)
        selected ??= label;
    }
  }
  return selected ? {name:selected.model,display_model:selected.model,vendor:selected.vendor ?? base.vendor,
    description:selected.description ?? base.description} : base;
}

function converterReferences(node) {
  const references = new Set();
  for (const field of ["extend", "fromZigbee", "toZigbee"]) {
    const value = property(node, field);
    if (!value) continue;
    function visit(item) {
      if (ts.isCallExpression(item) && field === "extend") references.add(item.expression.getText());
      if (ts.isPropertyAccessExpression(item) && field !== "extend") references.add(item.getText());
      ts.forEachChild(item, visit);
    }
    visit(value);
  }
  const datapoints = property(property(node, "meta"), "tuyaDatapoints");
  if (datapoints && ts.isArrayLiteralExpression(datapoints)) {
    for (const item of datapoints.elements) {
      if (!ts.isArrayLiteralExpression(item) || !item.elements[2]) continue;
      const converter = item.elements[2];
      references.add(ts.isCallExpression(converter) ? converter.expression.getText() : converter.getText().slice(0, 100));
    }
  }
  return [...references].sort();
}

export function compile(sources, manual, { audit = false } = {}) {
  const reserved = new Set(manual.map(key));
  const rows = [], candidates = new Map(), ambiguousModels = new Set();
  let definitionCount = 0;
  for (const { path, text } of sources) {
    const parsed = ts.createSourceFile(path, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
    if (parsed.parseDiagnostics.length) throw new Error(`TypeScript parse error: ${path}`);
    const modernAliases = new Map(parsed.statements.flatMap(statement => {
      if (!ts.isImportDeclaration(statement)) return [];
      const module = statement.moduleSpecifier.text;
      const bindings = statement.importClause?.namedBindings;
      if (/(^|\/)philips$/.test(module) && bindings && ts.isNamespaceImport(bindings)) {
        return [[bindings.name.text, "philips:namespace"]];
      }
      if (/(^|\/)ikea$/.test(module) && bindings && ts.isNamedImports(bindings)) {
        return bindings.elements.flatMap(entry => {
          const name = (entry.propertyName ?? entry.name).text;
          if (name === "ikeaLight") return [[entry.name.text, "ikea:light"]];
          if (name === "addCustomClusterManuSpecificIkeaUnknown") return [[entry.name.text, "ikea:emptyCluster"]];
          return [];
        });
      }
      if (module === "../converters/fromZigbee" && !statement.importClause?.isTypeOnly) {
        if (bindings && ts.isNamespaceImport(bindings)) return [[bindings.name.text, "legacy:fromZigbee"]];
        if (bindings && ts.isNamedImports(bindings)) return bindings.elements.filter(entry => !entry.isTypeOnly)
          .map(entry => [entry.name.text, `legacy:fromZigbee:${(entry.propertyName ?? entry.name).text}`]);
      }
      if (module === "../lib/exposes" && bindings && !statement.importClause?.isTypeOnly) {
        if (ts.isNamespaceImport(bindings)) return [[bindings.name.text, "legacy:exposes"]];
        return bindings.elements.filter(entry => !entry.isTypeOnly && (entry.propertyName ?? entry.name).text === "presets")
          .map(entry => [entry.name.text, "legacy:presets"]);
      }
      if (!/modernExtend$/.test(module)) return [];
      if (bindings && ts.isNamespaceImport(bindings)) return [[bindings.name.text, "*"]];
      if (bindings && ts.isNamedImports(bindings)) {
        return bindings.elements.map(entry => [entry.name.text, (entry.propertyName ?? entry.name).text]);
      }
      return [];
    }));
    const moduleScope = sourceConstants(parsed);
    function visit(node) {
      if (ts.isObjectLiteralExpression(node) && property(node, "model") && property(node, "vendor")
        && (property(node, "extend") || property(node, "exposes") || property(node, "zigbeeModel") || property(node, "fingerprint"))) {
        definitionCount++;
        const label = property(node, "model").getText().slice(0, 100);
        let parent = node.parent;
        while (parent && !ts.isFunctionLike(parent) && !ts.isBlock(parent)) parent = parent.parent;
        const constants = parent ? undefined : moduleScope;
        const value = staticResolver(constants).value;
        let vendor = "(dynamic)";
        try { vendor = value(property(node, "vendor")); } catch { /* counted separately */ }
        let selected;
        try { selected = identities(node, value); }
        catch (error) {
          const fingerprints = property(node, "fingerprint");
          if (fingerprints && ts.isArrayLiteralExpression(fingerprints)) {
            for (const entry of fingerprints.elements) {
              const model = ts.isSpreadElement(entry) && tuyaCall(entry.expression)
                ? entry.expression.arguments[0] : property(entry, "modelID");
              if (model && ts.isStringLiteral(model)) ambiguousModels.add(model.text);
            }
          }
          rows.push({ path, label, vendor, status: "Unsupported", reason: error.message,
            ...(audit && {issues:[{stage:"identity",component:"fingerprints",reason:error.message}],
              references:converterReferences(node)}) });
          return;
        }
        for (const identity of selected) {
          const inbound = audit && vendor === "Tuya" && property(node, "fromZigbee");
          const row = { path, label, vendor, ...identity,
            ...(audit && {references:converterReferences(node)}),
            ...(inbound && {from_zigbee: ts.isArrayLiteralExpression(inbound)
              ? inbound.elements.map(converter=>converter.getText()) : [inbound.getText()]}) };
          rows.push(row);
          const id = key(identity);
          if (reserved.has(id)) {
            Object.assign(row, { status: "Partially supported", reason: "Existing profile preserved; upstream behavior not reclassified" });
            continue;
          }
          const group = candidates.get(id) ?? [];
          group.push({row, node, modernAliases, constants});
          candidates.set(id, group);
        }
        return;
      }
      ts.forEachChild(node, visit);
    }
    visit(parsed);
  }
  const profiles = [];
  const audited = new WeakMap();
  for (const group of candidates.values()) {
    if (group.length !== 1) {
      for (const {row} of group) Object.assign(row, {status: "Unsupported", reason: "Duplicate fingerprint in upstream definitions"});
      continue;
    }
    const [{row, node, modernAliases, constants}] = group;
    const f = property(node, "fingerprint");
    const tuya = tuyaCall(f) || tuyaSpread(f);
    try {
      const value = staticResolver(constants).value;
      const from = property(node, "fromZigbee");
      const legacy = from && !property(node, "extend") && (!tuya ||
        row.vendor === "Tuya" && !property(node, "meta") && ts.isArrayLiteralExpression(from) && from.elements.every(converter =>
          !converter.getText().startsWith("legacy.")));
      const adapted = vendorZcl(node, row, modernAliases, constants);
      const profile = adapted ?? (tuya && !legacy
        ? convertTuyaDefinition(node, row.manufacturer, row.model, {generated:true})
        : {
            model: row.model, manufacturer: row.manufacturer,
            ...displayIdentity(node,row,value),
            ...(legacy
              ? legacySensorProfile(node, modernAliases, constants)
              : standardProfile(node, modernAliases, constants)),
          });
      // A spread of Tuya fingerprints identifies a protocol, not a brand.
      if (!adapted && tuyaSpread(f) && !legacy && row.vendor!=="Tuya") {
        if (!scalar(row.vendor) || row.vendor==="(dynamic)") throw new Error("unresolved Tuya vendor");
        profile.vendor=row.vendor;
      }
      if (![profile.vendor ?? "Tuya", profile.name ?? (adapted && profile.model), profile.description].every(scalar)) throw new Error("invalid profile metadata");
      profiles.push(profile);
      row.status = "Fully converted";
      if (adapted) {
        row.adapter = "vendor-zcl";
        const reason = profile.card === "thermostat" ? "Thermostat configuration requires independent verification"
          : profile.card === "light" ? "Hue effects require the Philips2 endpoint"
          : profile.vendor === "Philips" ? "Wall switch configuration requires independent verification" : undefined;
        if (reason) Object.assign(row,{status:"Partially supported",reason});
      }
    } catch (error) {
      const custom = ["configure", "onEvent", "fromZigbee", "toZigbee", "endpoint"].some(name => {
        const value = property(node, name);
        if (node.properties.some(prop => ts.isMethodDeclaration(prop) && prop.name.getText() === name)) return true;
        return value && (!ts.isArrayLiteralExpression(value) || value.elements.length > 0);
      });
      const hasData = property(node, "exposes") || property(node, "extend") || property(node, "meta");
      row.status = custom ? "Requires native Rust implementation" : hasData ? "Partially supported" : "Unsupported";
      row.reason = error.message;
      if (audit && !tuya) {
        if (!audited.has(node)) {
          const issues = [];
          standardProfile(node, modernAliases, constants, issues);
          audited.set(node, issues);
        }
        row.issues = [...audited.get(node)];
      }
      if (audit && !(row.issues ?? []).some(issue => issue.reason === error.message)) {
        const component = /^unsupported conversion ([^(]+)/.exec(error.message)?.[1]
          ?? /^unsupported Tuya setup option (.+)/.exec(error.message)?.[1]
          ?? (tuya ? "Tuya definition" : "profile metadata");
        (row.issues ??= []).unshift({stage:tuya ? "tuya" : "metadata",component,reason:error.message});
      }
    }
  }
  for (const row of rows) {
    if (row.model && row.manufacturer && row.status !== "Fully converted" && !reserved.has(key(row)))
      ambiguousModels.add(row.model);
  }
  const withheld = new Set();
  for (const row of rows) {
    if (!row.manufacturer && (row.status === "Fully converted" || row.adapter) && ambiguousModels.has(row.model)) {
      row.status = "Partially supported";
      row.reason = "Model fallback withheld because a specific variant needs review";
      withheld.add(row.model);
    }
  }
  return {profiles: profiles.filter(profile => profile.manufacturer || !withheld.has(profile.model)),
    definitions: rows, definitionCount};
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
  assert.deepEqual(catalog, read("tools/z2m-compiler/reference/legacy-tuya.json"));
  const legacyDigests = new Set(readFileSync(new URL("profiles/legacy-tuya-digests.txt", here), "utf8").trim().split("\n"));
  for (const digest of Object.values(profileDigests(catalog))) assert(legacyDigests.has(digest),
    "Missing migration digest for a legacy Tuya profile");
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

function catalogVersion(revision) {
  if (!/^[a-f0-9]{40}$/.test(revision)) throw new Error("invalid upstream revision");
  const hash = createHash("sha256");
  for (const file of ["tools/z2m-compiler/compiler.mjs", "tools/z2m-compiler/standard.mjs", "tools/z2m-compiler/static.mjs",
    "tools/z2m-compiler/pack.mjs", "tools/tuya-catalog/import.mjs", "src/devices/native_extend.rs", "src/devices/transform.rs", "src/devices/meter.rs", "src/devices/remote.rs", "src/devices/common.rs", "src/light_color.rs", "src/light_color_xy.bin", "src/z2m_light.rs", "src/devices/ikea.rs", "src/devices/philips.rs", "src/devices/hue_gradient_scenes.rs",
    "profiles/default.json", "tools/z2m-compiler/vendor-zcl.mjs"]) {
    const body = readFileSync(new URL(`../../${file}`, import.meta.url));
    hash.update(`${file}:${body.length}:`).update(body);
  }
  return `1-${revision.slice(0, 12)}-${hash.digest("hex").slice(0, 12)}`;
}

function main([action, ...args]) {
  if (action === "version" && args.length === 1) return console.log(catalogVersion(args[0]));
  if (action === "verify-reference" && args[0]) return verifyReference(readFileSync(args[0], "utf8"));
  if (!["build","audit"].includes(action) || args.length < 2 || args.length > (action === "audit" ? 2 : 3)) {
    throw new Error("usage: compiler.mjs build <upstream checkout> <output directory> [previous catalog.json] | audit <upstream checkout> <report.json> | verify-reference <pinned tuya.ts>");
  }
  const [checkout, output, previousPath] = args;
  const revision = execFileSync("git", ["-C", checkout, "rev-parse", "HEAD"], {encoding: "utf8"}).trim();
  const {license} = JSON.parse(readFileSync(join(checkout, "package.json"), "utf8"));
  if (license !== "MIT") throw new Error(`upstream license requires review: ${license}`);
  const version = catalogVersion(revision);
  const metadata = {version, source_commit: revision, license, compiler_revision: version.split("-").at(-1),
    compatibility: {schema_version:2, minimum_zhub_version:"0.1.7", required_capabilities:["declarative_encode_v1","attribute_endpoints_v1","electricity_meter_v1","ias_zone_v1","scaled_meter_reporting_v1","relay_bank_v1","remote_on_off_v1","standard_color_v1","zigbee_ota_v1","ikea_light_v1","ikea_via_color_v1","philips_light_v1"]}};
  const builtIn = JSON.parse(readFileSync(new URL("../../profiles/default.json", import.meta.url), "utf8")).profiles;
  const sources = sourceFiles(join(checkout, "src/devices")).map(path =>
    ({path: relative(checkout, path), text: readFileSync(path, "utf8")}));
  const result = compile(sources, builtIn, {audit:action === "audit"});
  if (action === "audit") {
    const report = catalogAudit(result, revision, 0);
    writeFileSync(output, JSON.stringify(report, null, 2) + "\n");
    return;
  }
  const profiles = result.profiles;
  if (profiles.some(p=>p.extends?.some(e=>e.type==="remote_on_off" && e.commands.includes("tuya_scene")))) {
    metadata.compatibility.required_capabilities.push("tuya_scene_v1");
  }
  if (profiles.some(p=>p.tuya_inching_reports && !p.tuya_switch_channels)) metadata.compatibility.required_capabilities.push("tuya_scene_inching_v1");
  if (profiles.some(p=>p.tuya_inching_reports)) metadata.compatibility.required_capabilities.push("tuya_inching_reports_v1");
  if (profiles.some(p=>p.tuya_startup_read)) metadata.compatibility.required_capabilities.push("tuya_startup_read_v1");
  if (profiles.some(p=>p.tuya_switch_channels)) metadata.compatibility.required_capabilities.push("tuya_switch_setup_v1");
  if (profiles.some(p=>p.extends?.some(e=>e.tuya_countdown))) {
    metadata.compatibility.required_capabilities.push("tuya_relay_countdown_v1");
  }
  if (profiles.some(profile => profile.legacy_tuya_relay)) {
    metadata.compatibility.required_capabilities.push("legacy_tuya_relay_v1");
  }
  if (profiles.some(profile => profile.legacy_tuya_sensor)) {
    metadata.compatibility.required_capabilities.push("legacy_tuya_sensors_v1");
  }
  if (profiles.some(profile => profile.tuya_state_report_only)) {
    metadata.compatibility.required_capabilities.push("tuya_report_only_state_v1");
  }
  if (profiles.some(profile => profile.features?.some(feature => feature.presets?.length))) {
    metadata.compatibility.required_capabilities.push("tuya_numeric_presets_v1");
  }
  if (profiles.some(profile => profile.features?.some(feature => feature.kind.type === "binary" && feature.kind.strict))) {
    metadata.compatibility.required_capabilities.push("tuya_strict_binary_lookup_v1");
  }
  if (profiles.some(profile => profile.extends?.some(extension =>
    extension.type === "light" && extension.color_temp && extension.color_temp.min === undefined))) {
    metadata.compatibility.required_capabilities.push("physical_color_temp_range_v1");
  }
  if (profiles.some(profile => profile.features?.some(feature => feature.zcl?.data_type === 0x39))) {
    metadata.compatibility.required_capabilities.push("float_measurements_v1");
  }
  if (profiles.some(profile => profile.extends?.some(extension =>
    extension.type === "ias_zone" && (extension.notification_only || extension.hidden_flags)))) {
    metadata.compatibility.required_capabilities.push("legacy_ias_zone_v1");
  }
  if (profiles.some(profile => profile.features?.some(feature => feature.zcl?.report_only || feature.kind.type === "bit_mask" ||
    feature.kind.operations?.some(operation => operation.op === "require_range")))) {
    metadata.compatibility.required_capabilities.push("legacy_measurements_v1");
  }
  if (profiles.some(profile => profile.features?.some(feature => feature.dp != null && feature.place === "hidden"))) {
    metadata.compatibility.required_capabilities.push("hidden_tuya_datapoints_v1");
  }
  const binary = pack(profiles, metadata);
  mkdirSync(output, {recursive: true});
  writeFileSync(join(output, "device-catalog.zpc"), binary);
  writeFileSync(join(output, "device-catalog.zpc.sha256"), `${createHash("sha256").update(binary).digest("hex")}  device-catalog.zpc\n`);
  writeFileSync(join(output, "catalog.json"), JSON.stringify({version: 1, profiles}, null, 2) + "\n");
  const previous = previousPath ? JSON.parse(readFileSync(previousPath, "utf8")) : undefined;
  if (previous && (previous.version !== 1 || !Array.isArray(previous.profiles))) throw new Error("invalid previous catalog");
  const counts = rows => Object.fromEntries(Object.entries(Object.groupBy(rows, row => row.status))
    .map(([status, matching]) => [status, matching.length]));
  const brandCoverage = Object.entries(Object.groupBy(result.definitions, row => row.vendor)).map(([vendor, matching]) => ({
    vendor, fingerprints_or_unresolved: matching.length, outcomes: counts(matching),
    fully_converted_percent: 100 * matching.filter(row => row.status === "Fully converted").length / matching.length,
  })).sort((a,b) => a.vendor.localeCompare(b.vendor));
  const blockerCounts = Object.entries(Object.groupBy(result.definitions.filter(row => row.reason), row => row.reason))
    .map(([reason, matching]) => ({reason, count: matching.length})).sort((a,b) => b.count - a.count);
  const report = {metadata, profiles: profiles.length, generated: result.profiles.length,
    ast_definition_count: result.definitionCount,
    unique_fingerprints: new Set(result.definitions.filter(row => row.model).map(key)).size,
    outcomes: counts(result.definitions), brand_coverage: brandCoverage, blockers: blockerCounts,
    changes: catalogChanges(profiles, previous?.profiles ?? []), definitions: result.definitions};
  writeFileSync(join(output, "report.json"), JSON.stringify(report, null, 2) + "\n");
  writeFileSync(join(output, "LICENSE.upstream"), readFileSync(join(checkout, "LICENSE")));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try { main(process.argv.slice(2)); }
  catch (error) { console.error(error); process.exitCode = 1; }
}
