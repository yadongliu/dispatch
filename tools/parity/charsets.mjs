// Regenerates src/mime/charsets.txt from the single byte tables of iconv-lite and the charset
// names of libmime, which the Node version uses for encoded words.
import { writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { original } from './run.mjs';

const require = createRequire(`${original}/node_modules/libmime/package.json`);
const iconv = require('iconv-lite');
const { default: aliases } = await import(pathToFileURL(`${original}/node_modules/libmime/dist/esm/charsets.js`));
iconv.encodingExists('utf8');
const tables = new Map();
const upper = Buffer.from(Array.from({ length: 128 }, (_, index) => 128 + index));
for (const name of Object.keys(iconv.encodings)) {
  if (name.startsWith('_') || iconv.getCodec(name).constructor.name !== 'SBCSCodec') continue;
  const key = [...iconv.decode(upper, name)].map(c => c.codePointAt(0).toString(16)).join(' ');
  tables.set(key, [...tables.get(key) ?? [], name]);
}
const lines = [
  ...Object.entries(aliases).map(([alias, name]) => `alias\t${alias}\t${name}`),
  ...[...tables].map(([table, names]) => `table\t${names.join(' ')}\t${table}`),
];
writeFileSync(fileURLToPath(new URL('../../src/mime/charsets.txt', import.meta.url)), lines.join('\n') + '\n');
console.log(`${lines.length} lines`);
