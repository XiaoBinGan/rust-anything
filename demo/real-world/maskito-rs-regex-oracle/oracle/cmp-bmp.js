// Compares the outputs of `node oracle/bmp.js` and `oracle bmp` line by line
// (as JSON values: the two sides order keys differently).
//
//   node oracle/cmp-bmp.js node-bmp.jsonl rust-bmp.jsonl
'use strict';

const fs = require('fs');
const util = require('util');

const [a, b] = process.argv.slice(2).map((f) => fs.readFileSync(f, 'utf8').split('\n').filter((l) => l.trim()));
const n = Math.min(a.length, b.length);
let differ = 0;
for (let i = 0; i < n; i++) {
  const x = JSON.parse(a[i]);
  const y = JSON.parse(b[i]);
  if (util.isDeepStrictEqual(x, y)) continue;
  differ++;
  if (differ <= 20) {
    const keys = Object.keys(x).filter((k) => !util.isDeepStrictEqual(x[k], y[k]));
    console.log(`c=${x.c.toString(16)}: ${keys.map((k) => `${k} node=${JSON.stringify(x[k])} jsre=${JSON.stringify(y[k])}`).join('; ')}`);
  }
}
console.log(
  JSON.stringify({ compared: n, differ, complete: a.length === 0x10000 && b.length === 0x10000, lengths: [a.length, b.length] }),
);
process.exit(differ === 0 ? 0 : 1);
