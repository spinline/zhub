import { fingerprint } from "./reference-context.mjs";

const directionBits = [["state",1],["get",4],["set",2]];
const number = value => value == null ? "n/a" : value.toFixed(2) + "%";
const percent = (n,d) => d ? Math.round(10000*n/d)/100 : null;
export const groupByFingerprint = rows => {
  const grouped = new Map();
  for (const row of rows) {
    const key = fingerprint(row);
    if (!grouped.has(key)) grouped.set(key,[]);
    grouped.get(key).push(row);
  }
  return grouped;
};

export function brightnessContractComplete(cases) {
  const checks = new Map(cases.filter(test=>test.domain === "brightness_contract")
    .map(test=>[test.brightness_case,test.status]));
  const rejected = ["negative-level","level-overflow","non-numeric","negative-transition","transition-overflow"];
  if (checks.size === 0 || rejected.some(key=>checks.get(key) !== "matched_rejection")) return false;
  const variants = ["declared-min","preserve-zero","preserve","force-on-zero","force-off",
    "force-off-fade","toggle","zero-transition","fractional","max-transition","percent"];
  const required = ["option","restore","fixed-on-level"];
  for (const state of ["on","off"]) {
    for (let value=0; value<256; value++) required.push(`${state}/${value}`);
    for (const variant of variants) required.push(`${state}/${variant}`);
  }
  return required.every(name=>checks.get(name) === "matched");
}

export function assessBehavior(row, inbound, outbound) {
  const differences = [], untested = [], coverage = [];
  const requirements = row.exposes ? [
    ...row.exposes.matching.map(item=>[item.id,item.feature]),
    ...row.exposes.missing.map(item=>[item.id,item.expected]),
    ...row.exposes.different.map(item=>[item.id,item.expected]),
  ].filter(([,feature])=>feature.path.length === 1) : [];
  const rootsByWire = new Map();
  for (const [id,feature] of requirements) {
    const existing = rootsByWire.get(feature.mqtt_property) ?? [];
    rootsByWire.set(feature.mqtt_property,[...existing,id]);
  }
  for (const [id, feature] of requirements) {
    const key = feature.mqtt_property;
    const commonInbound = inbound.filter(test => (test.observed_properties ?? []).includes(key) ||
      test.feature === key && (test.domain === "uint8_complete" || test.temperature_domain));
    const entry = {id,property:key,directions:{}};
    for (const [direction,bit] of directionBits) {
      if (!(feature.access & bit)) continue;
      const cases = direction === "state" ? commonInbound : outbound.filter(test =>
        (test.audit_property === id || !test.audit_property && rootsByWire.get(key)?.length === 1 &&
          (test.read_key === key || Object.hasOwn(test.message ?? {},key))) &&
        (direction === "get" ? Boolean(test.read_key) : !test.read_key));
      const failed = cases.filter(test=>test.status === "different");
      const matched = cases.filter(test=>test.status === "matched");
      const unresolved = cases.filter(test=>test.status === "unverified");
      const uniqueWireProperty = rootsByWire.get(key)?.length === 1;
      // Equality on a positive case proves that case only. A Boolean state
      // contract needs both raw values on reports and read responses, with no
      // additional cluster converter/message branches.
      const relevantProducer = test => test.property_producers?.[key] ?? test.converter_indices;
      const finiteProducer = index => row.converters?.from[index]?.types.every(
        type=>["attributeReport","readResponse"].includes(type));
      const observedBy = [...new Set(matched.filter(test => (test.observed_properties ?? []).includes(key))
        .flatMap(test=>relevantProducer(test) ?? []))];
      const booleanComplete = direction === "state" && uniqueWireProperty && feature.type === "binary" &&
        observedBy.length === 1 && finiteProducer(observedBy[0]) &&
        ["attributeReport","readResponse"].every(type=>[0,1].every(input=>matched.some(test=>
          test.domain === "boolean" && test.message_type === type && test.input === input &&
          relevantProducer(test)?.length === 1 && relevantProducer(test)[0] === observedBy[0])));
      const uint8Domain = direction === "state" && ["enum","numeric"].includes(feature.type) && uniqueWireProperty &&
        inbound.filter(test=>test.domain === "uint8_complete" && test.feature === key);
      const uint8Complete = Boolean(uint8Domain?.length) && uint8Domain.every(test=>test.status === "matched") &&
        observedBy.length === 1 && finiteProducer(observedBy[0]) &&
        ["attributeReport","readResponse"].every(type=>new Set(uint8Domain.filter(test=>test.message_type===type)
          .map(test=>test.input).filter(input=>Number.isInteger(input)&&input>=0&&input<256)).size === 256);
      const finiteSetComplete = direction === "set" && uniqueWireProperty && ["enum","binary"].includes(feature.type) &&
        (feature.type === "enum" ? feature.values : [feature.value_on,feature.value_off,feature.value_toggle])
          .filter(value=>value !== undefined).every(value=>matched.some(test=>test.domain === "finite" && Object.is(test.message[key],value))) &&
        matched.some(test=>test.domain === "finite");
      const brightnessComplete = direction === "set" && key === "brightness" && uniqueWireProperty &&
        brightnessContractComplete(cases);
      const getComplete = direction === "get" && uniqueWireProperty && matched.some(test=>test.domain === "get");
      const status = failed.length ? "different" : unresolved.length ? "unverified" :
        booleanComplete || uint8Complete || finiteSetComplete || brightnessComplete || getComplete ? "verified" : matched.length ? "sampled_match" : "untested";
      entry.directions[direction] = {status,passed:matched.length,failed:failed.length,unverified:unresolved.length};
      if (status === "different")
        differences.push({property:id,direction,cases:failed.map(test=>test.name)});
      if (status !== "verified" && status !== "different") untested.push({property:id,direction,status});
    }
    coverage.push(entry);
  }
  for (const test of [...inbound,...outbound].filter(test=>test.status==="different")) {
    if (!differences.some(item=>item.cases.includes(test.name)))
      differences.push({property:test.audit_property ?? test.feature ?? null,direction:test.read_key?"get":test.data?"state":"set",cases:[test.name]});
  }
  const fromSeen = new Set(inbound.filter(test=>test.status === "matched").flatMap(test=>test.converter_indices ?? []));
  const toSeen = new Set(outbound.filter(test=>test.status === "matched").flatMap(test=>test.converter_indices ?? []));
  const fromUntested = row.converters?.from.filter(converter=>!fromSeen.has(converter.index)) ?? [];
  const toUntested = row.converters?.to.filter(converter=>converter.required&&!toSeen.has(converter.index)) ?? [];
  const prerequisites = [];
  if (!row.exposes) prerequisites.push("Upstream definition or exposes unresolved");
  if (row.dynamic_exposes || row.context_conflict) prerequisites.push("Device-dependent exposes or matching require additional scenarios");
  if (row.source !== "generated") prerequisites.push("Packed profile is shadowed by another source");
  if (!["sampled_match","not_applicable"].includes(row.setup?.status)) prerequisites.push("Configure/reporting/binding differ or remain incompletely simulated");
  if (row.converters?.on_event) prerequisites.push("Manufacturer onEvent paths lack device-level validation");
  if (row.converters?.ota) prerequisites.push("Device-specific OTA behavior lacks device-level validation");
  if (fromUntested.length || toUntested.length) prerequisites.push("One or more converters have no matched test case");
  const intentionalExtensions = outbound.filter(test=>test.status === "intentional_extension")
    .map(test=>({case:test.name,...test.extension}));
  if (intentionalExtensions.length) prerequisites.push("Verified Zhub extension has no equivalent standalone reference behavior");
  const blockers = [
    ...(row.exposes && (row.exposes.matching.length !== row.exposes.total || row.exposes.duplicates.zhub.length) ? ["Exposes mismatch"] : []),
    ...prerequisites,
    ...(untested.length ? ["Incomplete converter coverage"] : []),
    ...(differences.length ? ["Converter differences"] : []),
  ];
  const fully = row.exposes?.total > 0 && row.exposes.matching.length === row.exposes.total &&
    !row.exposes.duplicates.zhub.length && !differences.length && !untested.length && !prerequisites.length;
  const status = fully ? "Fully Supported" : differences.length || row.setup?.status === "different" ? "Differences found" :
    inbound.length || outbound.length ? "Partially validated" : "Unverified";
  return {
    status, simulated:true, physical_hardware:"not_tested", prerequisites, blockers,
    coverage, untested, differences, intentional_extensions:intentionalExtensions, unexercised_converters:{from:fromUntested,to:toUntested},
    cases:{inbound:inbound.length,outbound:outbound.length,
      passed:[...inbound,...outbound].filter(test=>test.status==="matched").length,
      different:[...inbound,...outbound].filter(test=>test.status==="different").length,
      unverified:[...inbound,...outbound].filter(test=>test.status==="unverified").length},
  };
}

function featureName(id) {
  if (!id) return "unknown property";
  if (!id.startsWith("[")) return id;
  const [endpoint,...path] = JSON.parse(id);
  return path.join(".") + (endpoint ? " @ "+endpoint : "");
}

export function summarize(rows) {
  const totals = list => {
    const comparable = list.filter(row=>row.exposes);
    const expected = comparable.reduce((sum,row)=>sum+row.exposes.total,0);
    const matched = comparable.reduce((sum,row)=>sum+row.exposes.matching.length,0);
    return {profiles:list.length, compared:comparable.length, unresolved:list.length-comparable.length,
      expected_features:expected, matched_features:matched, exposes_percentage:percent(matched,expected),
      exact_exposes:comparable.filter(row=>row.exposes.matching.length===row.exposes.total&&!row.exposes.duplicates.zhub.length).length,
      fully_supported:list.filter(row=>row.behavior.status==="Fully Supported").length,
      converter_profiles_with_cases:list.filter(row=>row.behavior.cases.inbound+row.behavior.cases.outbound>0).length,
      physical_hardware_tested:0};
  };
  const brands = Object.entries(Object.groupBy(rows,row=>row.vendor))
    .map(([vendor,list])=>({vendor,...totals(list)})).sort((a,b)=>b.profiles-a.profiles || a.vendor.localeCompare(b.vendor));
  const issues = new Map();
  const count = (key,row) => {
    if (!issues.has(key)) issues.set(key,new Set());
    issues.get(key).add(fingerprint(row));
  };
  for (const row of rows) {
    for (const issue of row.exposes?.missing ?? []) count("Missing expose / "+issue.expected.path[0],row);
    for (const issue of row.exposes?.different ?? [])
      for (const difference of issue.differences) count("Expose "+difference.field+" / "+issue.expected.path[0],row);
    for (const converter of row.behavior.unexercised_converters.from)
      count(`Untested inbound / ${converter.cluster} (${converter.types.join(", ")})`,row);
    for (const converter of row.behavior.unexercised_converters.to)
      count("Untested outbound / "+(converter.keys.join(", ") || "keyless converter"),row);
    for (const difference of row.behavior.differences)
      count(`Behavior ${difference.direction} / ${featureName(difference.property)}`,row);
    if (row.setup?.status === "different" || row.setup?.status === "incomplete") count("Configure / "+row.setup.status,row);
    for (const operation of row.setup?.missing ?? []) count(`Configure ${operation.kind} / 0x${operation.cluster.toString(16)}`,row);
  }
  const blockerCounts = new Map();
  for (const row of rows) {
    if (row.behavior.status === "Fully Supported") continue;
    const blockers = new Set(row.behavior.blockers ?? []);
    for (const blocker of blockers) {
      const count = blockerCounts.get(blocker) ?? {blocker,affected:0,only_blocker:0};
      count.affected++;
      if (blockers.size === 1) count.only_blocker++;
      blockerCounts.set(blocker,count);
    }
  }
  const configure = Object.groupBy(rows,row=>row.setup?.status ?? "unresolved");
  return {...totals(rows),brands,blockers:[...blockerCounts.values()].sort((a,b)=>b.affected-a.affected),
    configure:Object.fromEntries(Object.entries(configure).map(([status,profiles])=>[status,profiles.length])),
    priorities:[...issues].map(([issue,ids])=>({issue,affected_profiles:ids.size}))
    .sort((a,b)=>b.affected_profiles-a.affected_profiles || a.issue.localeCompare(b.issue))};
}

function cell(value) {
  return String(value ?? "").replaceAll("|","\\|").replaceAll("<","&lt;").replace(/[\r\n]+/g," ");
}
const table = (headers,rows) => [
  "| "+headers.join(" | ")+" |",
  "| "+headers.map(()=> "---").join(" | ")+" |",
  ...rows.map(row=>"| "+row.map(cell).join(" | ")+" |"),
].join("\n");

export function markdown(report) {
  const {summary:s,profiles,provenance,case_totals:cases} = report;
  return [
    "# Exposes and converter validation",
    `Catalog ${report.catalog_version}. Upstream ${provenance.commit}, converters ${provenance.converter}, herdsman ${provenance.herdsman}.`,
    `**${s.compared}/${s.profiles}** profiles compared, **${s.matched_features}/${s.expected_features}** reference fields matched (${number(s.exposes_percentage)}). **${s.exact_exposes}** profiles have exact Exposes parity, **${s.fully_supported}** satisfy the modeled converter criteria, **0** physically tested.`,
    `Generated checks: ${cases.inbound} inbound and ${cases.outbound} outbound. ${cases.matched} matched, ${cases.different} differed and ${cases.unverified} were unverified. Both converters explicitly rejected ${cases.matched_rejection ?? 0} cases without sending frames. Zhub intentional extensions verified independently: ${cases.intentional_extension ?? 0}.`,
    `Configure scenarios: ${s.configure.sampled_match ?? 0} sampled matches, ${s.configure.different ?? 0} differences, ${s.configure.incomplete ?? 0} incomplete, ${s.configure.not_applicable ?? 0} without expected operations.`,
    "Comparisons use synthetic endpoints, fixed meter factors and selected raw values. Device-dependent data, custom hooks, radio timing and physical effects require separate tests. Additional Zhub features are listed without inflating the reference denominator.",
    "## Strict and functional evidence",
    table(["Category","Scenarios"],Object.entries(report.categories ?? {})),
    "Strict equality and independently verified extensions are separate. Invalid input, upstream faults and unanswered cases remain in the test denominator. Protocol contracts do not imply physical verification.",
    ...(report.functional_color ? [
      "## Functional color evidence",
      table(["Behavior proven independently","Scenarios"],Object.entries(report.functional_color)),
      `${report.strict_color_reference_exceptions ?? 0} reference color-sync exceptions remain unverified in strict parity. The separate raw-wire checks do not change any Fully Supported decision.`,
    ] : []),
    "## Work by affected profiles",
    table(["Finding","Profiles"],s.priorities.slice(0,25).map(p=>[p.issue,p.affected_profiles])),
    "## Fully Supported blockers",
    table(["Blocker","Affected profiles","Only blocker"],s.blockers.map(b=>[b.blocker,b.affected,b.only_blocker])),
    "## Brands",
    table(["Vendor","Profiles","Compared","Exact Exposes","Feature parity","Fully supported"],
      s.brands.map(b=>[b.vendor,b.profiles,b.compared,b.exact_exposes,number(b.exposes_percentage),b.fully_supported])),
    "## Profiles",
    table(["Model","Manufacturer","Total","Matched","Missing","Schema differences","Behavior differences","Unverified directions","Exposes parity","Converter status","Remaining blockers"], profiles.map(row=>[
      row.model,row.manufacturer,row.exposes?.total ?? "n/a",row.exposes?.matching.length ?? "n/a",
      row.exposes?.missing.map(item=>item.expected.path.join(".")).join(", ") ?? "reference unresolved",
      row.exposes?.different.map(item=>item.expected.path.join(".")+": "+item.differences.map(d=>d.field).join("/")).join(", "),
      [...new Set(row.behavior.differences.map(item=>`${featureName(item.property)} (${item.direction})`))].join(", "),
      row.behavior.untested.map(item=>`${featureName(item.property)} (${item.direction})`).join(", "),
      number(row.exposes?.percentage),row.behavior.status,(row.behavior.blockers ?? []).join(", ")])),
    "",
  ].join("\n\n");
}
