import { compare, random, require } from './run.mjs';
const { simpleParser } = require('mailparser');
const { below, pick, next } = random(Number(process.argv[2] ?? 1));
const pieces = ['a', 'Jane', 'user@example.com', 'b@evil.org', '@', '@', '.', '<', '<', '>', '>', '(', ')', '"', '"', ',', ';', ':', '[', ']', '\\', ' ', ' ', '  ', '\t', 'x@[IPv6:2001:db8::1]',
  '@relay:', '"a b"@example.com', '=?utf-8?Q?Ren=C3=A9?=', '=?utf-8?Q?a=40b.example?=', '=?utf-8?B?PHhAeS56Pg==?=', 'c@xn--mnchen-3ya.example', '@xn--a-ecp.ru', '@xn--99999999', 'é', '日本', '\u00a0', '\u3000', '\x01', '\x7f', '_', '-', "'", 'Team:', 'Doe, Jane <j@example.com>', '(note)', 'example .com', '. org'];
const inputs = Array.from({ length: Number(process.argv[3] ?? 15000) }, () => Array.from({ length: 1 + below(9) }, () => pick(pieces)).join(next() < 0.2 ? ' ' : ''));
// mailparser cuts a final no-break space in half and reports a replacement character.
await compare('address', inputs.filter(text => !/\u00a0\s*$/.test(text)), async text => {
  const { to } = await simpleParser(`To: ${text}\r\n\r\n`);
  return [to ?? []].flat().flatMap(item => item.value).flatMap(item => item.group ?? [item])
    .flatMap(item => item.address ? [[item.name.toWellFormed(), item.address.toWellFormed()]] : []);
});
