const fingerprint = row => row.model ? JSON.stringify([row.model, row.manufacturer ?? null]) : null;

export function catalogAudit(result, upstream, manualCount) {
  const fingerprints = new Map();
  const issues = new Map();
  const references = new Map();
  const tuyaInboundGroups = new Map();
  let unresolved = 0;
  let preserved = 0;
  const unresolvedRows = [];

  function tally(row, id, single) {
    const findings = row.issues ?? [{stage:"matching", component:"fingerprints", reason:row.reason}];
    for (const issue of findings) {
      const key = JSON.stringify([issue.stage, issue.component, issue.reason]);
      const entry = issues.get(key) ?? {...issue, blocked: new Set(), sole: new Set(), unresolved: 0};
      if (id) {
        entry.blocked.add(id);
        if (single) entry.sole.add(id);
      } else {
        entry.unresolved++;
      }
      issues.set(key, entry);
    }
    for (const name of row.references ?? []) {
      if (!id) continue;
      const devices = references.get(name) ?? new Set();
      devices.add(id);
      references.set(name, devices);
    }
  }

  for (const row of result.definitions) {
    if (row.status === "Fully converted") continue;
    if (row.reason === "Existing profile preserved; upstream behavior not reclassified") {
      preserved++;
      continue;
    }
    const id = fingerprint(row);
    if (!id) {
      unresolved++;
      tally(row, null, false);
      unresolvedRows.push(row);
    } else {
      const group = fingerprints.get(id) ?? [];
      group.push(row);
      fingerprints.set(id, group);
    }
  }

  for (const [id, group] of fingerprints) {
    for (const row of group) {
      // Multiple definitions for one identity can never unlock it on their own.
      const single = group.length === 1 && row.issues?.length === 1 && row.issues[0].stage === "converter";
      tally(row, id, single);
      if (row.from_zigbee) {
        const key = JSON.stringify(row.from_zigbee);
        const entry = tuyaInboundGroups.get(key) ?? {converters:row.from_zigbee, fingerprints:new Set()};
        entry.fingerprints.add(id);
        tuyaInboundGroups.set(key, entry);
      }
    }
  }

  return {
    upstream,
    catalog_profiles: result.profiles.length + manualCount,
    upstream_definitions: result.definitionCount,
    blocked_fingerprints: fingerprints.size,
    unresolved_identity_definitions: unresolved,
    preserved_profile_rows: preserved,
    methodology: {
      blocked: "Distinct model and manufacturer pairs where the exact diagnostic was observed.",
      sole: "Distinct pairs with only one observed Modern Extend conversion issue. An upper bound, not a release count.",
      unresolved: "Definitions without a fingerprint resolvable by the compiler. Excluded from fingerprint totals.",
      referenced: "Converter references in blocked definitions. Presence alone does not imply a blocker.",
      limitations: "Modern Extend diagnostics continue after independent failures; unresolved extension lists and Tuya conversions can still stop at the first failing stage.",
    },
    blockers: [...issues.values()].map(({blocked, sole, ...issue}) =>
      ({...issue, blocked_fingerprints:blocked.size, sole_converter_blocker:sole.size}))
      .sort((a,b) => b.blocked_fingerprints - a.blocked_fingerprints || a.component.localeCompare(b.component)),
    references: [...references].map(([component, devices]) => ({component, blocked_fingerprints: devices.size}))
      .sort((a,b) => b.blocked_fingerprints - a.blocked_fingerprints || a.component.localeCompare(b.component)),
    tuya_from_zigbee_groups: [...tuyaInboundGroups.values()]
      .map(({converters, fingerprints})=>({converters, blocked_fingerprints:fingerprints.size}))
      .sort((a,b)=>b.blocked_fingerprints-a.blocked_fingerprints),
    definitions: [...fingerprints.values()].flat().concat(unresolvedRows),
  };
}
