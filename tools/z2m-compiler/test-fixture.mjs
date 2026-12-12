// Regenerate from catalog output only. This file is never an input to compilation.
import {readFileSync,writeFileSync} from "node:fs";
import {join} from "node:path";
import assert from "node:assert/strict";
import {pack} from "./pack.mjs";

const [directory,action]=process.argv.slice(2);
const read=name=>JSON.parse(readFileSync(join(directory,name),"utf8"));
const report=read("report.json");
const models=new Set(report.definitions.filter(row=>row.adapter==="vendor-zcl").map(row=>row.model));
const profiles=read("catalog.json").profiles.filter(p=>models.has(p.model) && !p.manufacturer);
assert(profiles.length>0 && profiles.length===models.size,"incomplete automatic ZCL sample");
const bytes=pack(profiles,{version:"unit-test",source_commit:report.metadata.source_commit,license:report.metadata.license});
const fixture=new URL("../../tests/fixtures/automatic.zpc",import.meta.url);
if (action==="--write") writeFileSync(fixture,bytes);
else assert(bytes.equals(readFileSync(fixture)),"ZCL sample changed. Review the diff and regenerate with --write");
