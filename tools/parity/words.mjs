import { pathToFileURL } from 'node:url';
import { createRequire } from 'node:module';
import { compare, random, require } from './run.mjs';
const { default: libmime } = await import(pathToFileURL(createRequire(require.resolve('mailparser')).resolve('libmime').replace('/cjs/', '/esm/')));
const { below, pick, next } = random(Number(process.argv[2] ?? 1));
const charsets = ['utf-8', 'UTF-8', 'utf8', 'iso-8859-1', 'ISO_8859-15', 'windows-1252', 'win1251', 'cp1250', 'latin2', 'l5', 'koi8-r', 'us-ascii', 'utf-8*en', 'gb2312', 'GBK', 'big5', 'shift_jis', 'euc-kr', 'euc-jp', 'cp437', 'macintosh', 'unknown-8bit', 'x-made-up', 'utf-7', 'hex', '1251', 'iso8859-9', 'tis-620', 'bad charset', '', 'iso-8859-16'];
const encoder = new TextEncoder();
const samples = ['Résumé', 'a_b c', '日本語', '😀', 'x', '=?', '?=', '', 'Привет'];
const bytes = () => next() < 0.7 ? Buffer.from(encoder.encode(pick(samples))) : Buffer.from(Array.from({ length: below(8) }, () => 32 + below(224)));
const q = b => [...b].map(c => c === 32 ? pick(['_', ' ', '=20']) : c < 127 && c > 32 && ![61, 63, 95].includes(c) ? String.fromCharCode(c) : '=' + pick([c.toString(16).padStart(2, '0'), c.toString(16).padStart(2, '0').toUpperCase()])).join('');
const word = () => {
  const b = bytes(), charset = next() < 0.4 ? 'utf-8' : pick(charsets);
  const cut = next() < 0.3 ? below(b.length + 1) : 0;
  const one = part => next() < 0.5 ? `=?${charset}?${pick('Qq')}?${q(part)}?=` : `=?${charset}?${pick('Bb')}?${part.toString('base64').replace(/=+$/, next() < 0.2 ? '' : '$&')}?=`;
  return cut ? one(b.subarray(0, cut)) + pick(['', ' ', '\r\n ']) + one(b.subarray(cut)) : one(b);
};
const plain = () => pick(['Re: ', 'hello', ' ', '  ', '\t', '"', '=?', '?=', '=? x', '=?utf-8?X?abc?=', '=?utf-8?Q?a', '?', '=', '=C3= A9', 'é', '=?utf-8?q?a=\r\n C3=A9?=']);
const inputs = Array.from({ length: Number(process.argv[3] ?? 40000) }, () => Array.from({ length: 1 + below(5) }, () => next() < 0.6 ? word() : plain()).join(''));
// How many replacement characters malformed East Asian text gives is up to the decoder.
const eastAsian = /=\?(gb2312|gbk|big5|shift_jis|euc-kr|euc-jp)\?/i;
const valid = inputs.filter(text => !eastAsian.test(text));
await compare('words', valid, text => libmime.decodeWords(text).toWellFormed());

// Every byte in every charset that messages commonly name.
const single = ['iso-8859-1', 'iso-8859-2', 'iso-8859-5', 'iso-8859-7', 'iso-8859-8', 'iso-8859-9', 'iso-8859-15', 'windows-1250', 'windows-1251', 'windows-1252', 'windows-1253', 'windows-1254', 'windows-1255', 'windows-1256', 'windows-1257', 'windows-1258', 'windows-874', 'koi8-r', 'koi8-u', 'macintosh', 'cp437', 'cp850', 'cp866'];
const tables = single.map(charset => ({ charset, input: Buffer.from(Array.from({ length: 256 }, (_, i) => i)).toString('base64') }));
const texts = [['gb2312', 'c4e3bac3a3ac'], ['gbk', 'c4e3a1a4'], ['gb18030', '94' + '39da33'], ['big5', 'a7da'], ['shift_jis', '93fa967b8cea81608163'], ['euc-jp', 'c6fccbdcb8eca1c1'], ['iso-2022-jp', '1b2442467c4b5c386c1b2842'], ['euc-kr', 'c7d1b1db'], ['ks_c_5601-1987', 'c7d1b1db'], ['cp949', 'b0a18141'], ['utf-16', 'feff00410042'], ['utf-16', 'fffe41004200'], ['utf-16le', '41004200'], ['utf-16be', '00410042'], ['utf-16', '00410042']]
  .map(([charset, hex]) => ({ charset, input: Buffer.from(hex, 'hex').toString('base64') }));
await compare('charset', [...tables, ...texts], ({ charset, input }) => libmime.decodeWords(`=?${charset}?B?${input}?=`).toWellFormed());
