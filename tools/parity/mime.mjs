// Composes the same messages here and with nodemailer, and compares what mailparser reads back.
import { compare, random, require } from './run.mjs';
const { simpleParser } = require('mailparser');
const MailComposer = require('nodemailer/lib/mail-composer');
const { below, pick, next } = random(Number(process.argv[2] ?? 1));
const address = () => `${pick(['a', 'jane.doe', "o'neil", 'x+tag', 'long'.repeat(12)])}${below(100)}@${pick(['example.com', 'Mail.Example.ORG', 'a-b.example'])}`;
const list = (least, most) => Array.from({ length: least + below(most - least + 1) }, address);
const id = () => `<${pick(['a', 'b'.repeat(80), 'c.d'])}${below(1000)}@example.com>`;
const words = ['Hello', 'world', 'é', 'café', '日本語のテキスト', '😀', 'Привет', '=', '=3D', '=?utf-8?Q?x?=', '=?utf-8?Q?a b?=', '=?', '?=', '"quoted"', '.', '..', '-', 'x'.repeat(90), 'From', '<b>bold</b>', '\t', ' ', '  ', '_', '\x01', '\x7f', '&amp;'];
const text = (size, breaks) => Array.from({ length: below(size) }, () => pick(words) + pick(breaks)).join('');
const inputs = Array.from({ length: Number(process.argv[3] ?? 3000) }, () => {
  const body = pick([['text'], ['html'], ['text', 'html']]);
  const most = pick([4, 40, 200]);
  return { from: address(), to: list(1, 12), cc: list(0, 2), bcc: list(0, 2), subject: text(14, ['', ' ', ' ']), messageId: id(),
    ...(next() < 0.5 ? { inReplyTo: id() } : {}), references: Array.from({ length: below(6) }, id),
    ...Object.fromEntries(body.map(key => [key, text(most, ['', ' ', ' ', '\n', '\r\n', ' \r\n', '\r\n\r\n'])])) };
});
async function read(mime) {
  // Everything is ASCII, and lines fit the limit unless one word alone is longer.
  const long = mime.split('\r\n').some(line => line.length > 78 && /\S\s+\S/.test(line.slice(line.indexOf(': ') + 2)));
  const mail = await simpleParser(mime.replace(/\r?\n/g, '\r\n'));
  const people = field => field ? field.value.map(item => [item.name, item.address]) : [];
  // Line breaks reach every server as CRLF, and a final one may be added.
  const body = value => value ? value.replace(/\r\n?/g, '\n').replace(/\n+$/, '') : '';
  return { valid: !/[^\x00-\x7f]/.test(mime) && !long, from: people(mail.from), to: people(mail.to), cc: people(mail.cc), bcc: people(mail.bcc),
    subject: mail.subject ?? '', messageId: mail.messageId, inReplyTo: mail.inReplyTo, references: mail.references, date: mail.date,
    text: body(mail.text), html: body(mail.html), type: mail.headers.get('content-type').value };
}
await compare('mime', inputs, async input => {
  const mime = new MailComposer({ ...input, date: new Date(1.7e12) }).compile();
  mime.keepBcc = true;
  return { ...await read((await mime.build()).toString()), valid: true };
}, read);
