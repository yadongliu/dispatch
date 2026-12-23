// Compares response parsing and message structures with imapflow, on valid and damaged responses.
import { pathToFileURL } from 'node:url';
import { compare, original, random, require, skip } from './run.mjs';
const load = path => import(pathToFileURL(`${original}/node_modules/imapflow/dist/esm/${path}`));
const { default: parser } = await load('handler/imap-parser.js');
const { formatMessageResponse } = await load('tools.js');
const iconv = require('iconv-lite');
const { below, pick, next } = random(Number(process.argv[2] ?? 1));
const count = Number(process.argv[3] ?? 40000);

let literals;
const words = ['', 'a', 'Hello world', '=?utf-8?Q?R=C3=A9sum=C3=A9?=', '"Quoted Name"', 'back\\slash', 'é', 'report.pdf', "utf-8''na%20me%5F.pdf", 'NIL', 'x (y) [z]', '=?utf-8?B?8J+YgA==?=', ' padded ', "utf-8'en'%C3%A9", 'Text', 'UTF-8'];
const string = value => {
  if (value === null) return 'NIL';
  if (next() < 0.1) { const bytes = Buffer.from(value); literals.push(bytes); return `{${bytes.length}}\r\n`; }
  return '"' + value.replace(/[\\"]/g, '\\$&') + '"';
};
const maybe = value => next() < 0.15 ? 'NIL' : string(value);
const list = (n, item) => n ? '(' + Array.from({ length: n }, item).join(' ') + ')' : 'NIL';
const address = () => '(' + [maybe(pick(words)), 'NIL', maybe(pick(['joe', 'Jane.Doe', ''])), maybe(pick(['example.com', 'EXAMPLE.org', '']))].join(' ') + ')';
const addresses = () => list(below(4), address).replaceAll(') (', next() < 0.5 ? ')(' : ') (');
const envelope = () => '(' + [maybe(pick(['Wed, 01 Jan 2020 00:00:00 +0000', 'nonsense', '1 Feb 2021 10:00 EST'])), maybe(pick(words)), ...Array.from({ length: 6 }, addresses), maybe(pick(['<a@b>', ' <a@b>\t'])), maybe('<c@d>')].join(' ') + ')';
const keys = ['name', 'NAME', 'filename', 'charset', 'filename*', 'filename*0', 'filename*1', 'filename*0*', 'filename*1*', 'filename*2*', 'name*', 'start'];
const parameters = () => next() < 0.3 ? 'NIL' : list(1 + below(4), () => `${string(pick(keys))} ${string(pick(words))}`);
const tail = () => ['NIL', next() < 0.4 ? 'NIL' : `(${string(pick(['attachment', 'INLINE']))} ${parameters()})`, pick(['NIL', '"EN"', '("en" "fr")']), 'NIL'].slice(0, below(5));
const leaf = depth => {
  const kind = pick(['text', 'TEXT', 'text', 'application', 'image', 'message']);
  const parts = [string(kind), string(kind === 'message' ? 'RFC822' : pick(['plain', 'HTML', 'pdf'])), parameters(), maybe('<id@x>'), maybe('desc'), maybe(pick(['7BIT', 'base64', 'Quoted-Printable'])), pick(['10', '0', '99999', 'NIL', '"12"', '1.5'])];
  if (kind === 'message') parts.push(envelope(), depth > 4 ? leaf(depth) : body(depth + 1), '7');
  if (/text/i.test(kind) && next() < 0.9) parts.push(pick(['3', 'NIL']));
  return '(' + [...parts, ...tail()].join(' ') + ')';
};
const body = (depth = 0) => depth < 4 && next() < 0.45
  ? '(' + Array.from({ length: 1 + below(3) }, () => body(depth + 1)).join('') + ' ' + [string(pick(['MIXED', 'alternative', 'related'])), ...(next() < 0.5 ? [parameters(), ...tail().slice(1)] : [])].join(' ') + ')'
  : leaf(depth);
const flags = () => '(' + pick(['', '\\Seen', '\\Seen \\Flagged', '\\Seen\\Flagged', '$Junk custom \\Seen \\Seen', '\\*', 'é', 'NIL']) + ')';
const items = [
  () => `UID ${pick([1, 42, 4294967295, 99999999999, 'x', 0])}`, () => `FLAGS ${flags()}`, () => `ENVELOPE ${envelope()}`, () => `BODYSTRUCTURE ${body()}`,
  () => `INTERNALDATE "${pick(['03-Nov-2026 12:00:00 +0000', ' 3-Nov-2026 12:00:00 -0430', 'invalid'])}"`, () => `BODY[HEADER.FIELDS (REFERENCES)] ${string('References: <a@b>\r\n\r\n')}`,
  () => `BODY[${pick(['1', '1.2', 'TEXT', ''])}]${pick(['', '<0>', '<16384>'])} ${maybe(pick(words))}`, () => `RFC822.SIZE 123`, () => `MODSEQ (12)`, () => `X-GM-MSGID 1278455344230334865`,
];
const others = [
  () => `* LIST (${pick(['\\HasNoChildren', '\\Noselect \\HasChildren', ''])}) ${pick(['"/"', 'NIL', '"\\\\"'])} ${pick(['INBOX', '"a b"', 'a[b]c', '&ZeVnLIqe-', string('x')])}`,
  () => `* SEARCH ${pick(['', '1 2 3', '1  2 ', '5 (MODSEQ 12)', 'x', '1:3'])}`, () => `* ${pick(['OK', 'NO', 'bad', 'BYE', 'PREAUTH'])} ${pick(['', 'text', '[UIDNEXT 4] next', '[PERMANENTFLAGS (\\Seen \\*)] ok', '[COPYUID 9 1:3,5 6:9] done', '[REFERRAL imap://x/[y]] moved', '[BADCHARSET (a b)]', '[x', '[] y', '[CAPABILITY IMAP4rev1 AUTH=PLAIN] hi'])}`,
  () => `* CAPABILITY IMAP4rev1 ID MOVE`, () => `A1 OK [READ-ONLY] done`, () => `+ ${pick(['', 'go on', 'VXNlcm5hbWU6'])}`, () => '+', () => `* 3 EXISTS`, () => `* ESEARCH (TAG "A1") UID ALL 1:4,9`, () => '* FLAGS (\\Seen \\Draft)', () => 'NO tagless', () => '* 5 EXPUNGE',
];
const noise = ['(', ')', '"', '\\', ' ', '[', ']', '{', '}', '*', '%', '\0', 'é', 'NIL', '<', '>', '~', ',', ':', '{0}\r\n'];
const inputs = Array.from({ length: count }, () => {
  literals = [];
  let line = next() < 0.7 ? `* ${1 + below(9)} FETCH (${Array.from({ length: 1 + below(4) }, () => pick(items)()).join(' ')})` : pick(others)();
  while (next() < 0.2) { const at = below(line.length + 1); line = line.slice(0, at) + (next() < 0.7 ? pick(noise) : '') + line.slice(at + below(3)); }
  return { line: Buffer.from(line).toString('base64'), literals: literals.map(bytes => bytes.toString('base64')), shown: line };
});
const nested = n => `* 1 FETCH (UID 5 BODYSTRUCTURE ${'('.repeat(n)}"a"${')'.repeat(n)} FLAGS (\\Seen))`;
for (const line of [nested(90), nested(98), nested(99), nested(150), '* LIST ' + '('.repeat(120) + ')'.repeat(120)]) inputs.push({ line: Buffer.from(line).toString('base64'), literals: [], shown: line.slice(0, 40) });

const tree = token => token === null ? null : Array.isArray(token) ? token.map(tree)
  : { value: Buffer.isBuffer(token.value) ? token.value.toString() : token.value, ...(token.section ? { section: token.section.map(tree) } : {}) };
const ms = value => { const at = value instanceof Date ? value.getTime() : NaN; return Number.isNaN(at) ? null : at; };
const part = node => ({ part: node.part ?? null, type: node.type, parameters: node.parameters ?? {}, id: node.id ?? null, encoding: node.encoding ?? null,
  size: node.size ?? null, disposition: node.disposition ?? null, dispositionParameters: node.dispositionParameters ?? {}, children: (node.childNodes ?? []).map(part) });
const people = list => (list ?? []).filter(entry => entry.address).map(entry => [entry.name, entry.address]);
await compare('response', inputs, async ({ line, literals }) => {
  let parsed;
  const bytes = literals.map(text => Buffer.from(text, 'base64'));
  try { parsed = await parser(Buffer.from(line, 'base64'), { literals: bytes, maxResponseTokens: 4096 }); } catch { return skip; } // Reading more than the original is fine.
  const command = (parsed.command ?? '').toUpperCase();
  if (!/^\d+$/.test(command) || parsed.attributes?.[0]?.value?.toUpperCase?.() !== 'FETCH') {
    let attributes = (parsed.attributes ?? []).map(tree), text = '';
    if (parsed.numbers) attributes = [...parsed.numbers.map(value => ({ value: String(value) })), ...attributes];
    if (parsed.attributes?.at(-1)?.type === 'TEXT') text = attributes.pop().value;
    return { tag: parsed.tag, command, text, attributes };
  }
  let row;
  try { row = await formatMessageResponse(parsed, { path: 'x' }); } catch { return skip; }
  const { envelope } = row;
  return { uid: row.uid ?? null, flags: row.flags ? [...row.flags] : null, date: ms(row.internalDate), headers: row.headers?.toString?.() ?? null,
    parts: Object.fromEntries([...row.bodyParts ?? []].filter(([, value]) => value).map(([key, value]) => [key, value.toString()]).sort(([a], [b]) => a < b ? -1 : 1)),
    structure: row.bodyStructure ? part(row.bodyStructure) : null,
    envelope: envelope ? { date: ms(envelope.date), subject: envelope.subject ?? null, from: people(envelope.from), replyTo: people(envelope.replyTo), to: people(envelope.to), cc: people(envelope.cc),
      inReplyTo: envelope.inReplyTo ?? null, messageId: envelope.messageId ?? null } : null };
});
const paths = Array.from({ length: 5000 }, () => Array.from({ length: below(8) }, () => pick(['a', '&', '-', '/', 'é', '日本', '😀', ' ', '~', '\t', ',', '+'])).join(''));
await compare('path', paths.filter(path => !/&/.test(path) || /^[\x20-\x7e]*$/.test(path) && !/&[^-]*\//.test(path)), path =>
  [iconv.encode(path, 'utf-7-imap').toString(), /&/.test(path) ? iconv.decode(Buffer.from(path), 'utf-7-imap').toWellFormed() : path]);
