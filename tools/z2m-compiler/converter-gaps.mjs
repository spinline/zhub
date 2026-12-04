import {readFileSync,writeFileSync} from "node:fs";
import {resolve} from "node:path";
import {fileURLToPath} from "node:url";

const coverageBlocker = "Incomplete converter coverage";
const differenceBlocker = "Converter differences";
const sortByImpact = (a,b)=>b.profiles-a.profiles || a.key.localeCompare(b.key);

function describeGap(entry, direction, proof) {
  const key=entry.property;
  if (proof.status==="different") return proof.valid_color_commands_verified
    ? "Geçerli renk komutları doğrulandı. Strict parity farkları açık"
    : "Dönüştürücü çıktıları farklı";
  if (proof.status==="unverified") return `${proof.unverified} karşılaştırma sonuçsuz. Bu kayıt, vaka nedenini içermiyor`;
  if (proof.status==="untested") return "Bu özellik ve yöne bağlanan eşleşmiş vaka yok";
  if (direction==="get") return "Özelliğe özgü eşleşen okuma komutu gerekli";
  if (key==="brightness" && direction==="set") return "Açık/kapalı durumları, ham değer aralığı, geçiş ve ret vakaları tamamlanmalı";
  if (["color_temp","color_temp_startup"].includes(key)) return "Renk sıcaklığı aralığı ve özel değerler için tam kapsam gerekli";
  if (direction==="set") return "Örnekler eşleşti. Bu veri tipi için tam SET kapsamı kanıtlanmadı";
  return "Örnekler eşleşti. Özelliği üreten converter ve ham veri kapsamı doğrulanmalı";
}

export function converterGaps(report, vendor="Philips") {
  const profiles = report.profiles.filter(row=>row.vendor===vendor && row.behavior.blockers.length)
    .map(row=>{
      const gaps = row.behavior.coverage.flatMap(entry=>Object.entries(entry.directions)
        .filter(([,proof])=>proof.status!=="verified")
        .map(([direction,proof])=>({feature:entry.id,property:entry.property,direction,status:proof.status,
          passed:proof.passed,failed:proof.failed,unverified:proof.unverified,reason:describeGap(entry,direction,proof)})));
      return {model:row.model,manufacturer:row.manufacturer,gaps,
        ...(row.coverage_expansion && {coverage_expansion:row.coverage_expansion}),
        behavioral_extensions:row.behavior.intentional_extensions.length,
        remaining_blockers:row.behavior.blockers.filter(blocker=>blocker!==coverageBlocker),
        unexercised_converters:row.behavior.unexercised_converters,
        converter_differences:row.behavior.differences};
    }).sort((a,b)=>a.gaps.length-b.gaps.length || a.model.localeCompare(b.model));
  function summarize(list) {
    const features=new Map(), directions=new Map(), groups=new Map();
    for (const profile of list) {
      const signatures=new Set();
      for (const gap of profile.gaps) {
        const key=JSON.stringify([gap.feature,gap.direction]);
        signatures.add(key);
        if (!directions.has(key)) directions.set(key,{key,feature:gap.feature,direction:gap.direction,profiles:0,statuses:{},reasons:{}});
        const summary=directions.get(key);
        summary.profiles++;
        summary.statuses[gap.status]=(summary.statuses[gap.status]??0)+1;
        summary.reasons[gap.reason]=(summary.reasons[gap.reason]??0)+1;
      }
      const profileFeatures=new Set(profile.gaps.map(gap=>gap.feature));
      for (const feature of profileFeatures) features.set(feature,(features.get(feature)??0)+1);
      const key=JSON.stringify([...signatures].sort());
      if (!groups.has(key)) groups.set(key,{key,profiles:0,directions:signatures.size,models:[]});
      const group=groups.get(key);
      group.profiles++;
      group.models.push({model:profile.model,manufacturer:profile.manufacturer});
    }
    const onlyCoverage=list.filter(profile=>profile.remaining_blockers.length===0);
    const onlyDifferences=list.filter(profile=>profile.remaining_blockers.length===1 &&
      profile.remaining_blockers[0]===differenceBlocker && profile.gaps.every(gap=>gap.status==="different"));
    return {profiles:list.length,
      only_converter_coverage:onlyCoverage.length,
      only_converter_differences:onlyDifferences.length,
      single_direction:onlyCoverage.filter(profile=>profile.gaps.length===1),
      single_feature:onlyCoverage.filter(profile=>profile.gaps.length && new Set(profile.gaps.map(gap=>gap.feature)).size===1),
      features:[...features].map(([key,profiles])=>({key,profiles})).sort(sortByImpact),
      directions:[...directions.values()].sort(sortByImpact),
      coverage_groups:[...groups.values()].sort((a,b)=>a.directions-b.directions || sortByImpact(a,b))};
  }
  const priority=profiles.filter(profile=>profile.behavioral_extensions===0);
  return {vendor,catalog_version:report.catalog_version,provenance:report.provenance,
    priority:summarize(priority),all:summarize(profiles),profiles};
}

function propertyLabel(key) {
  const [endpoint,...path]=JSON.parse(key);
  return path.join(".")+(endpoint==null ? "" : ` @ ${endpoint}`);
}

export function converterGapMarkdown(report) {
  const {priority,all}=report;
  const table=(head,rows)=>[`| ${head.join(" | ")} |`,`| ${head.map(()=>"---").join(" | ")} |`,
    ...rows.map(row=>`| ${row.join(" | ")} |`)].join("\n");
  const count=(row,status)=>row.statuses[status]??0;
  const rows=all.directions.map(overall=>{
    const row=priority.directions.find(item=>item.key===overall.key) ?? {profiles:0,statuses:{},reasons:{}};
    return [propertyLabel(overall.feature),overall.direction.toUpperCase(),row.profiles,overall.profiles,
      count(row,"sampled_match"),count(row,"untested"),count(row,"unverified"),count(row,"different"),
      Object.keys(row.reasons).join(". ")];
  });
  return [
    `# ${report.vendor} converter doğrulama açıkları`,
    `Katalog ${report.catalog_version} içinde doğrulaması eksik **${all.profiles}** profil var. Doğrulanmış uzantısı bulunmayan grup **${priority.profiles}** profil içeriyor.`,
    `Öncelikli grupta tek engel kategorisi converter kapsamı olan **${priority.only_converter_coverage}**, tek özelliği açık olan **${priority.single_feature.length}**, tek GET, SET veya STATE kontrolü açık olan **${priority.single_direction.length}** profil var.`,
    `Yalnızca converter farkı kalan profil sayısı **${priority.only_converter_differences}**.`,
    "## Kalan engeller",
    table(["Engel","Profil"],Object.entries(report.profiles.reduce((counts,profile)=>{
      for (const blocker of new Set([...profile.remaining_blockers,...(profile.gaps.length ? [coverageBlocker] : [])]))
        counts[blocker]=(counts[blocker]??0)+1;
      return counts;
    },{})).sort((a,b)=>b[1]-a[1])),
    "## Özellik başına profil sayısı",
    table(["Özellik","Öncelikli profil","Tüm profiller"],all.features.map(row=>[
      propertyLabel(row.key),priority.features.find(item=>item.key===row.key)?.profiles??0,row.profiles])),
    "## GET, SET ve STATE açıkları",
    table(["Özellik","Kontrol","Öncelikli profil","Tüm profiller","Örnekler eşleşti","Eşleşen vaka yok","Doğrulanamadı","Fark bulundu","Öncelikli gruptaki neden"],rows),
    "## En az sayıda açık kontrolü olan gruplar",
    table(["Profil","Açık kontrol / profil","Özellik ve yön"],priority.coverage_groups.map(group=>[
      group.profiles,group.directions,JSON.parse(group.key).map(key=>{
        const [property,direction]=JSON.parse(key);
        return `${propertyLabel(property)} ${direction.toUpperCase()}`;
      }).join(", ")])),
    "Model bazında açık kontroller, vaka sayıları ve grup üyeleri JSON çıktısında yer alıyor.",
  ].join("\n\n")+"\n";
}

if (process.argv[1] && resolve(process.argv[1])===fileURLToPath(import.meta.url)) {
  const [input,prefix,vendor]=process.argv.slice(2);
  if (!input || !prefix) throw new Error("Usage: converter-gaps.mjs <parity.json> <output prefix> [vendor]");
  const report=converterGaps(JSON.parse(readFileSync(input,"utf8")),vendor);
  writeFileSync(prefix+".json",JSON.stringify(report,null,2)+"\n");
  writeFileSync(prefix+".md",converterGapMarkdown(report));
}
