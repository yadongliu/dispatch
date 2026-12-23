import { compare, random, require } from './run.mjs';
const { MailParser } = require('mailparser');

const { below, pick, next } = random(Number(process.argv[2] ?? 1));
const tags = ['a', 'p', 'div', 'span', 'b', 'ul', 'ol', 'li', 'table', 'tr', 'td', 'th', 'tbody', 'thead', 'h1', 'h2', 'h4', 'h6', 'pre', 'blockquote',
  'section', 'body', 'html', 'head', 'title', 'style', 'script', 'textarea', 'xmp', 'option', 'select', 'button', 'svg', 'math', 'mi', 'desc', 'dl', 'dt', 'dd', 'form', 'article', 'o:p', 'x-y', 'É', 'sTyle', 'center', 'font'];
const voids = ['br', 'hr', 'img', 'wbr', 'input', 'link', 'meta', 'BR'];
const words = ['hello', 'a', 'word', 'Straße', 'ﬁne', '日本語テキスト', '😀', 'x'.repeat(30), 'y'.repeat(90), 'undefined'.repeat(12), 'averylongwordwithoutbreaks'.repeat(3), 'İi', 'ΑΣ', '-', '.'];
const spaces = [' ', '  ', '\n', '\r\n', '\t', '\r', '\f', '\u200b', '\u00a0', '\ufeff', '\u3000', ''];
const entities = ['&amp;', '&lt;', '&nbsp;', '&copy', '&copy;', '&notit;', '&notin;', '&amp', '&#65;', '&#x41', '&#x80;', '&#0;', '&#xD800;', '&#99999999999999999999;', '&#;', '&#x;', '&', '&&', '&bogus;', '&NotEqualTilde;',
  '&parallel;', '&paralx', '&para', '&fjlig;', '&Afr;', '&am', '&hellip;', '&zwnj;', '&ampx', '&ltx=', '&CounterClockwiseContourIntegral;', '&centerdot;', '&not', '&nota', '&#8203;', '&rsquo;', '&eacute', '&Eacutex'];
const values = ['http://example.com/?a=1&amp;b=2', '#top', 'mailto:me@example.com', 'mailto:', '/path', '', 'x&copy=1', 'x&copy', 'x&paralx=1', '3', '27', '0', '-2', '1.5', 'abc', '4000', '49', '0x10', ' 7 ', '1e3', '99999', 'i', 'I', 'a', 'A', '1', '788', 'img.png', 'Some alt', '1e21', '14444'];
const names = ['href', 'src', 'alt', 'start', 'type', 'class', 'HREF', 'constructor', 'title'];
const text = () => { let out = ''; for (let i = below(8); i >= 0; i--) out += pick([pick(words), pick(words), pick(spaces), pick(spaces), pick(entities), 'cid', ' ']); return out; };
const attributes = () => { let out = ''; for (let i = below(4); i > 0; i--) { const v = pick(values); out += pick([' ', ' ', '\n', '/', '  ']) + pick(names) + pick(['', '=', ' = ']) + pick([`"${v}"`, `'${v}'`, v.replace(/ /g, ''), '']); } return out; };
const odd = ['<!-- c -->', '<!-->', '<!--->', '<!-- a --->', '<!doctype html>', '<?xml ?>', '<![CDATA[x]]>', '</>', '</ p>', '</br>', '</p>', '< b>', '<', '>', '<3', '</3 >', '<!', '<!-', '<!--', '</', '<a', '<a href="x', '<b ', '<b /', '</b ', '<sc', '<scr>', '<title', '</title', '</styl', '<br/', '<a href=x', '<script/>', '<svg/>', '<title/>', '</div foo'];
function build(depth) {
  let out = '';
  for (let i = below(5); i >= 0; i--) {
    const kind = next();
    if (kind < 0.4) out += text();
    else if (kind < 0.5) out += `<${pick(voids)}${attributes()}${pick(['', '/', ' /'])}>`;
    else if (kind < 0.57) out += pick(odd);
    else if (depth > 0) {
      const tag = pick(tags);
      out += `<${tag}${attributes()}${next() < 0.03 ? '/' : ''}>` + build(depth - 1) + (next() < 0.85 ? `</${next() < 0.05 ? pick(tags) : tag}>` : '');
    }
  }
  return out;
}
const listy = () => `<ol start="${pick(values)}" type="${pick(['a', 'A', 'i', 'I', '1', 'x', ''])}">${Array.from({ length: 1 + below(12) }, () => `<li>${build(1)}</li>${pick(['', '\n', '<!--c-->', 'x', '<b>y</b>'])}`).join('')}</ol>`;
const inputs = Array.from({ length: Number(process.argv[3] ?? 6000) }, (_, i) => i % 6 === 0 ? listy() : build(1 + below(6)));
inputs.push('', '<b>'.repeat(1000) + 'x', '<b>'.repeat(1001) + 'x', '<option><p>'.repeat(700) + 'x', '<option><p>'.repeat(499) + 'x', '<div><li>'.repeat(499) + 'x', '<ul><li>'.repeat(400) + 'x', '<ul><li>'.repeat(300) + 'x');

function reference(html) {
  const parser = new MailParser({ skipTextToHtml: true, skipTextLinks: true, maxHtmlLengthToParse: 4 << 20 });
  return new Promise((resolve, reject) => {
    let text;
    parser.on('error', reject);
    parser.on('data', part => { if (part.type === 'text') text = part.text; });
    // Dispatch encodes the text as UTF-8 next, which replaces half of a surrogate pair.
    parser.on('end', () => resolve(text?.toWellFormed()));
    parser.end(Buffer.from(`Content-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n${html}`));
  });
}
await compare('html', inputs, reference);
