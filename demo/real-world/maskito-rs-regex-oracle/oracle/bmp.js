// The Node side of `oracle bmp` (examples/oracle.rs): for every code unit c,
// the units matched by /c/gi, by /[c]/gi, the units not matched by /[^c]/gi,
// and the units u for which /(?-i:(c))\1/gi matches "c u"; each over all
// code units (a two-byte string) and over the Latin-1 units only (a
// one-byte string in V8).
//
//   node oracle/bmp.js > node-bmp.jsonl
//   target/release/examples/oracle bmp > rust-bmp.jsonl
//   cmp node-bmp.jsonl rust-bmp.jsonl
'use strict';

const fs = require('fs');

function fromCodes(codes) {
  let s = '';
  for (let i = 0; i < codes.length; i += 4096) s += String.fromCharCode.apply(null, codes.slice(i, i + 4096));
  return s;
}

const allCodes = Array.from({ length: 0x10000 }, (_, i) => i);
const all = fromCodes(allCodes);
const latin1 = fromCodes(allCodes.slice(0, 0x100));
const hex = (c) => '\\u' + c.toString(16).padStart(4, '0');

function hits(re, s) {
  re.lastIndex = 0;
  const out = [];
  let m;
  while ((m = re.exec(s)) !== null) out.push(m.index);
  return out;
}

function misses(found, length) {
  const out = [];
  let k = 0;
  for (let i = 0; i < length; i++) {
    if (k < found.length && found[k] === i) k++;
    else out.push(i);
  }
  return out;
}

const fd = 1;
let buf = [];
for (let c = 0; c <= 0xffff; c++) {
  const line = { c };
  const shapes = [
    ['char', hex(c), false],
    ['class', `[${hex(c)}]`, false],
    ['negclass', `[^${hex(c)}]`, true],
  ];
  for (const [name, pat, negate] of shapes) {
    const re = new RegExp(pat, 'gi');
    for (const [suffix, input] of [['', all], ['1', latin1]]) {
      const found = hits(re, input);
      line[name + suffix] = negate ? misses(found, input.length) : found;
    }
  }
  const re = new RegExp(`(?-i:(${hex(c)}))\\1`, 'gi');
  for (const [suffix, units] of [['', allCodes], ['1', allCodes.slice(0, 0x100)]]) {
    const codes = [];
    for (const u of units) codes.push(c, u);
    const input = fromCodes(codes);
    line['backref' + suffix] = hits(re, input)
      .filter((i) => i % 2 === 0)
      .map((i) => i / 2);
  }
  buf.push(JSON.stringify(line));
  if (buf.length >= 512) {
    fs.writeSync(fd, buf.join('\n') + '\n');
    buf = [];
  }
}
if (buf.length) fs.writeSync(fd, buf.join('\n') + '\n');
