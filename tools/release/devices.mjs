import {readFileSync, writeFileSync} from 'node:fs';
const {profiles} = JSON.parse(readFileSync(process.argv[2], 'utf8'));
const cell = value => String(value ?? '').replace(/[\r\n]+/g,' ').replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('|','&#124;');
const rows = profiles.map(p => [p.vendor || (p.manufacturer?.startsWith('_TZ') ? 'Tuya' : '—'), p.name || p.model, p.model, p.manufacturer || '—', p.description].map(cell).join(' | ')).sort();
writeFileSync(process.argv[3], `# Supported devices

${rows.length.toLocaleString('en-US')} profiles in this catalog snapshot. Search with Ctrl+F or ⌘F. Match the manufacturer as well as the model, especially for TS0601. A dash indicates an unspecified field. Built-in definitions and generic cluster support are separate.

A profile means Zhub has a device definition. Check the [release reports](https://github.com/spinline/zhub/releases) for simulated coverage and unresolved differences. Physical verification varies by device. Zhub compiles catalog profiles from [zigbee-herdsman-converters](https://github.com/Koenkk/zigbee-herdsman-converters) under the MIT license. See [NOTICE](https://github.com/spinline/zhub/blob/main/NOTICE).

Vendor | Product | Zigbee model | Manufacturer | Description
---|---|---|---|---
${rows.join('\n')}
`);
