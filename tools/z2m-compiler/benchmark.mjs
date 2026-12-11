import { readFileSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { pack } from "./pack.mjs";

const [directory, catalogPath] = process.argv.slice(2);
if (!directory || !catalogPath) throw new Error("usage: benchmark.mjs <output directory> <catalog.json>");
const template = JSON.parse(readFileSync(catalogPath, "utf8")).profiles
  .find(profile => profile.name === "ZF24Pro");
if (!template) throw new Error("benchmark reference profile missing");
mkdirSync(directory, { recursive: true });
for (const count of [100, 1000, 5000, 10000]) {
  const profiles = Array.from({length: count}, (_, i) => ({
    ...template, model: `BENCH-${String(i).padStart(5, "0")}`, manufacturer: "Benchmark",
  }));
  const buffer = pack(profiles, {version: "benchmark", source_commit: "0".repeat(40), license: "MIT"});
  const file = join(directory, `catalog-${count}.zpc`);
  writeFileSync(file, buffer);
  console.log(count, buffer.length, file);
}
