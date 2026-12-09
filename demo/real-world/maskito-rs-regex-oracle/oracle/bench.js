// Times in Node what `oracle bench` (examples/oracle.rs) times in jsre.
//
//   node oracle/bench.js
'use strict';

const NUMBER_MASK = '^([−\\-\\–\\—\\ー]?\\$?|\\$?[−\\-\\–\\—\\ー]?)[\\d\\s]*([\\.,бю]\\d{0,2})?$';
const cases = [
  [String.raw`^\d{2}\/\d{2}$`, '', '12/34abcde'],
  [String.raw`^\d{2}\/\d{2}$`, '', '1234567890'],
  [String.raw`^\d{2}\/\d{2}$`, '', '12/34'],
  [String.raw`^-?\d*(?:[.,]\d*)?$`, '', '-12345.678'],
  [NUMBER_MASK, '', '−$1 234 567.89'],
  [NUMBER_MASK, '', '1 234 567,8'],
  [String.raw`(?<=\d)(?=(\d{3})+(?!\d))`, 'g', '1234567.89'],
  [String.raw`\D`, 'g', '+7 (999) 123-45-67'],
];

function time(n, f) {
  let sink = 0;
  for (let i = 0; i < n / 10; i++) sink += f();
  const t = process.hrtime.bigint();
  for (let i = 0; i < n; i++) sink += f();
  return [Number(process.hrtime.bigint() - t) / n, sink];
}

for (const [p, f, input] of cases) {
  const re = new RegExp(p, f);
  const [execNs, hits] = time(2_000_000, () => {
    re.lastIndex = 0;
    const m = re.exec(input);
    return m === null ? 0 : m.index + m[0].length + 1;
  });
  const [testNs] = time(2_000_000, () => {
    re.lastIndex = 0;
    return re.test(input) ? 1 : 0;
  });
  let line = `/${p}/${f} on ${JSON.stringify(input)} (${input.length} units): exec ${execNs.toFixed(1)} ns, test ${testNs.toFixed(1)} ns (check ${hits})`;
  if (re.global) {
    const [ns, total] = time(500_000, () => input.replace(re, ' ').length);
    line += `, replace(re, ' ') ${ns.toFixed(1)} ns (check ${total})`;
  }
  console.log(line);
}
