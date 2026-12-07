// Times Maskito (the adapter bundled with esbuild) against the port, per call and in batches.
// Every row first checks that both give the same results on its inputs.
//
//   node rust/maskito-rs/bench/bench.mjs <maskito checkout>   (after scripts/prepare.sh, TZ=UTC)
import { createRequire } from 'node:module'
import { isDeepStrictEqual } from 'node:util'
import { pathToFileURL } from 'node:url'
import os from 'node:os'
import path from 'node:path'

if (!process.argv[2]) throw new Error('usage: node rust/maskito-rs/bench/bench.mjs <maskito checkout>')
const root = path.resolve(process.argv[2])
const require = createRequire(import.meta.url)
const port = require(path.join(root, 'rust/maskito-rs/index.cjs'))
const orig = await import(pathToFileURL(path.join(root, 'projects/rust-adapter/dist/maskito.mjs')).href)

const median = xs => [...xs].sort((a, b) => a - b)[xs.length >> 1]
// ns per call: the median of 7 rounds, each long enough to take about 200 ms.
const time = (f, perRound) => {
  for (let i = 0; i < perRound / 10 + 1; i++) f()
  const rounds = []
  for (let r = 0; r < 7; r++) {
    const t0 = process.hrtime.bigint()
    for (let i = 0; i < perRound; i++) f()
    rounds.push(Number(process.hrtime.bigint() - t0) / perRound)
  }
  return median(rounds)
}
const calibrate = f => {
  const t0 = process.hrtime.bigint()
  let n = 0
  while (Number(process.hrtime.bigint() - t0) < 50e6) { f(); n++ }
  return Math.max(1, n * 4)
}
const fmt = ns => ns >= 1e6 ? `${(ns / 1e6).toFixed(2)} ms` : ns >= 1e3 ? `${(ns / 1e3).toFixed(2)} µs` : `${ns.toFixed(0)} ns`
const rows = []
const row = (label, o, r) => {
  const want = o(), got = r()
  if (!isDeepStrictEqual(want, got)) throw new Error(`${label}: results differ\n${JSON.stringify(want).slice(0, 300)}\n${JSON.stringify(got).slice(0, 300)}`)
  const a = time(o, calibrate(o)), b = time(r, calibrate(r))
  rows.push([label, fmt(a), fmt(b), `${(a / b).toFixed(2)}x`])
}

const masks = {
  number: { kind: 'number', params: { thousandSeparator: ' ', decimalSeparator: ',', maximumFractionDigits: 2, prefix: '$ ' } },
  date: { kind: 'date', params: { mode: 'dd/mm/yyyy', separator: '/' } },
  time: { kind: 'time', params: { mode: 'HH:MM:SS' } },
  dateTime: { kind: 'dateTime', params: { dateMode: 'dd/mm/yyyy', timeMode: 'HH:MM' } },
  phone: { kind: 'pattern', params: { mask: ['+', '7', ' ', '(', ...Array(3).fill({ source: '\\d' }), ')', ' ', ...Array(3).fill({ source: '\\d' }), '-', { source: '\\d' }, { source: '\\d' }, '-', { source: '\\d' }, { source: '\\d' }] } },
}
const typed = {
  number: ['1234567,89', '12', '-5000', '$ 123 456', '0,5', '999999999'],
  date: ['01022023', '31/12/1999', '1', '29022024'],
  time: ['235959', '12:34', '9'],
  dateTime: ['0102202312:30', '31/12/1999, 23:59'],
  phone: ['79991234567', '+7 (999) 12', '9'],
}
for (const [kind, spec] of Object.entries(masks)) {
  const values = typed[kind]
  let i = 0, j = 0
  row(`transform, ${kind} mask (per call)`,
    () => orig.transform(spec, values[i++ % values.length]),
    () => port.transform(spec, values[j++ % values.length]))
}
const d1 = new Date('2020-01-01T00:00:00.000Z')
row('parseNumber', () => orig.parseNumber('1 234 567,89', masks.number.params), () => port.parseNumber('1 234 567,89', masks.number.params))
row('stringifyNumber', () => orig.stringifyNumber(1234567.89, masks.number.params), () => port.stringifyNumber(1234567.89, masks.number.params))
row('parseDate', () => orig.parseDate('01/02/2024', masks.date.params), () => port.parseDate('01/02/2024', masks.date.params))
row('stringifyDate', () => orig.stringifyDate(d1, masks.date.params), () => port.stringifyDate(d1, masks.date.params))
row('parseTime', () => orig.parseTime('12:34:56', masks.time.params), () => port.parseTime('12:34:56', masks.time.params))
row('stringifyTime', () => orig.stringifyTime(45296000, masks.time.params), () => port.stringifyTime(45296000, masks.time.params))

// Many values at once: Maskito in a loop against the port's batch class (all cores) and
// `transformEach` (one call, one core).
for (const count of [1000, 10000]) {
  const values = Array.from({ length: count }, (_, i) => String((i * 7919.13) % 1e7).replace('.', ','))
  const batch = new port.TransformBatch(values)
  row(`${count.toLocaleString('en-US')} numbers: loop vs TransformBatch`,
    () => values.map(v => orig.transform(masks.number, v)),
    () => batch.run(masks.number))
  row(`${count.toLocaleString('en-US')} numbers: transformEach`,
    () => orig.transformEach(masks.number, values),
    () => port.transformEach(masks.number, values))
}
// The date and phone masks in batches: their specs cost more to cross than a number mask's, and
// a batch sends the spec once.
const pad = n => String(n).padStart(2, '0')
const many = {
  dates: ['date', Array.from({ length: 1000 }, (_, i) => `${pad(1 + i % 28)}${pad(1 + i % 12)}${1950 + i % 80}`)],
  'phone numbers': ['phone', Array.from({ length: 1000 }, (_, i) => String(79990000000 + i * 7919))],
}
for (const [label, [kind, values]] of Object.entries(many)) {
  const batch = new port.TransformBatch(values)
  row(`1,000 ${label}: loop vs TransformBatch`,
    () => values.map(v => orig.transform(masks[kind], v)),
    () => batch.run(masks[kind]))
  row(`1,000 ${label}: transformEach`,
    () => orig.transformEach(masks[kind], values),
    () => port.transformEach(masks[kind], values))
}

const cpu = os.cpus()
console.log(`${cpu[0].model.trim()}, ${cpu.length} logical cores, Node ${process.version}, load ${os.loadavg().map(x => x.toFixed(2)).join(' ')}`)
console.log('| Call | Maskito | Rust | Speedup |')
console.log('| --- | ---: | ---: | ---: |')
for (const r of rows) console.log(`| ${r.join(' | ')} |`)
