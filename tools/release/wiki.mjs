import {mkdirSync, readFileSync, writeFileSync} from "node:fs";
import {join} from "node:path";

const root = "https://github.com/spinline/zhub";
const out = process.argv[2];
if (!out) throw Error("Pass the output directory for the Wiki");
mkdirSync(out, {recursive:true});
const groups = {
    "Getting started": {hardware:"Radio compatibility", installation:"Installation", configuration:"Configuration and backups"},
    "Devices": {devices:"Supported devices", catalog:"Device catalog", controls:"Reporting and scenes", ota:"Firmware updates"},
    "Integrations": {mqtt:"MQTT", matter:"Matter"},
    "Reference": {troubleshooting:"Troubleshooting", comparison:"Zhub and Zigbee2MQTT", development:"Building from source"},
};
const pages = Object.assign({}, ...Object.values(groups));
const link = key => root + "/wiki/" + pages[key].replaceAll(" ", "-");
const nav = Object.entries(groups).map(([section, entries]) =>
    '### '+section+'\n\n'+Object.keys(entries).map(key => '- ['+pages[key]+']('+link(key)+')').join('\n')
).join('\n\n');
const write = (name, body) => writeFileSync(join(out,name+".md"),body.trim()+"\n");
write("_Sidebar", `[**Zhub documentation**](${root}/wiki)\n\n${nav}\n\n[Downloads](${root}/releases) · [Support](${root}/issues)`);
write("Home", `# Zhub documentation

Run your Zigbee network on a Linux router, single-board computer or server. Control devices locally from a browser and connect MQTT or Matter when you need them.

**New installation?** [Check your radio](${link("hardware")}), then [install Zhub](${link("installation")}) and open \`http://<host>:8099\` on a trusted network. Choose **Permit join** to pair your first device.

**Upgrading an existing hub?** [Back up the network](${link("configuration")}#backup-and-restore) before replacing the application. Wait for any firmware transfer to finish.

![Zhub lights](https://raw.githubusercontent.com/spinline/zhub/main/docs/screenshots/lights.jpg)

${nav}

[Download Zhub](${root}/releases/tag/v0.2.0) · [Report a problem](${root}/issues/new/choose) · [Security](${root}/blob/main/SECURITY.md)`);
for (const key of Object.keys(pages)) {
    const source = readFileSync("docs/"+key+".md","utf8");
    const body = source.replace(/^# .*\n+/, "").replace(/\]\(([\w-]+)\.md(#[^)]*)?\)/g, (_,name,fragment="") =>
        "]("+(Object.hasOwn(pages,name) ? link(name) : root+"/blob/main/docs/"+name+".md")+fragment+")")
        .replaceAll("](../profiles/", "]("+root+"/blob/main/profiles/");
    write(pages[key].replaceAll(" ", "-"), body);
}
write("_Footer", `[Documentation home](${root}/wiki) · [Source and corrections](${root}/tree/main/docs) · [Release notes](${root}/blob/main/CHANGELOG.md)`);
