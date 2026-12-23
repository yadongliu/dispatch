import { compare, random } from './run.mjs';
const { below, pick, next } = random(Number(process.argv[2] ?? 1));
const pad = (n, width = 2) => String(n).padStart(width, '0');
const days = ['Mon', 'Tue', 'Wed', 'Thursday', 'fri', 'Sat', 'Sun', 'mar', 'Xyz'];
const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'June', 'jul', 'AUG', 'Sept', 'Oct', 'November', 'Dec', 'Foo'];
const zones = ['+0000', '-0400', '+0530', '+05:30', '+1', '-08', 'GMT', 'UTC', 'EST', 'PDT', 'Z', 'UT', '', '', 'GMT+2', 'GMT-0700 (Pacific Daylight Time)', '(CET)', '+0100 (CET)', '+000', '-', '+12345', 'CEST', 'z', '+0200 GMT', '+99:99', '+01:75', '-0000', 'MSK'];
const year = () => pick([1970 + below(80), 1970 + below(80), below(100), pad(below(100)), 100 + below(900), 10000 + below(9999), 1900 + below(70)]);
const time = () => pick([`${pad(below(24))}:${pad(below(60))}:${pad(below(60))}`, `${pad(below(24))}:${pad(below(60))}`, `${below(26)}:${below(70)}:${below(70)}`, `${pad(below(24))}:${pad(below(60))}:${pad(below(60))}.${below(100000)}`, `${below(13)}:${pad(below(60))} ${pick(['AM', 'pm', 'PM'])}`, '24:00:00', '24:00:01', '12:30.5', '1::5', '']);
const forms = [
  () => `${pick(days)}, ${below(33)} ${pick(months)} ${year()} ${time()} ${pick(zones)}`,
  () => `${below(32)} ${pick(months)} ${year()} ${time()} ${pick(zones)}`,
  () => `${pad(below(32))}-${pick(months)}-${year()} ${time()} ${pick(zones)}`,
  () => `${pick(days)} ${pick(months)} ${below(32)} ${time()} ${year()}`,
  () => `${pick(days)} ${pick(months)} ${below(32)} ${year()} ${time()} ${pick(zones)}`,
  () => `${pad(below(13))}/${pad(below(32))}/${year()} ${time()}`,
  () => `${pad(year(), 4)}-${pad(below(14))}-${pad(below(33))}${pick(['T', ' ', 't', ''])}${time()}${pick(['Z', '', '+01:00', '-0730', ' +0100', 'z'])}`,
  () => `${pick(['+', '-'])}${pad(below(300000), 6)}-${pad(1 + below(12))}-${pad(1 + below(28))}T00:00:00Z`,
  () => `${year()}/${below(13)}/${below(32)} ${time()}`,
];
const noise = ['', ' ', ',', '.', '-', '(x (y) z)', ')', '(', '1', 'at', ':', '\t', 'é', '\u00a0', '/', '٣'];
const inputs = Array.from({ length: Number(process.argv[3] ?? 40000) }, () => {
  let text = pick(forms)();
  while (next() < 0.25) { const at = below(text.length + 1); text = text.slice(0, at) + pick(noise) + text.slice(at + below(2)); }
  return text;
});
inputs.push('', 'invalid-date', ' 3-Nov-2026 12:00:00 +0000', '2026-03-08T02:30:00', '2026-11-01T01:30:00', '8 Mar 2026 02:30', '1 Nov 2026 01:30', '29 Mar 2026 01:30');
await compare('date', inputs, text => { const ms = new Date(text).getTime(); return Number.isNaN(ms) ? null : ms; });
