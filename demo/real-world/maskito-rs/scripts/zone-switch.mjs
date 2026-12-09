// Maskito against the port after the program changes its time zone. Maskito makes its default min
// and max dates and the `Intl.DateTimeFormat` that `stringifyDate` reads when its module loads,
// and keeps them when `process.env.TZ` changes later, while every other `Date` method follows the
// new zone; the port has to do the same. Loads both in the zone it starts in, then assigns each
// zone of the list to `process.env.TZ` and compares the date functions on dates from 1899 to 2040
// and at the ends of the range.
//
//   TZ=Asia/Tokyo node rust/maskito-rs/scripts/zone-switch.mjs <maskito checkout> [port's index.cjs]
import { createRequire } from 'node:module'
import { isDeepStrictEqual } from 'node:util'
import { pathToFileURL } from 'node:url'
import path from 'node:path'

if (!process.argv[2]) throw new Error('usage: node scripts/zone-switch.mjs <maskito checkout> [index.cjs]')
const root = path.resolve(process.argv[2])
const require = createRequire(import.meta.url)
const port = require(path.resolve(process.argv[3] ?? path.join(root, 'rust/maskito-rs/index.cjs')))
const orig = await import(pathToFileURL(path.join(root, 'projects/rust-adapter/dist/maskito.mjs')).href)

const ZONES = [
  'America/New_York', 'Asia/Kolkata', 'Pacific/Kiritimati', 'Pacific/Pago_Pago',
  'Australia/Lord_Howe', 'America/Sao_Paulo', 'Europe/Dublin', 'UTC', '', null,
]
const plain = v => {
  if (v instanceof Date) return { date: v.getTime() }
  if (Array.isArray(v)) return v.map(plain)
  return v
}
const call = f => {
  try {
    return plain(f())
  } catch (e) {
    return { error: `${e?.name}: ${e?.message}` }
  }
}

const DAY = 86400000
const instants = [-62135596800000, -62135596800001, -62135650000000, 253402300799999, 253402300800000, 253402250000000]
for (let t = Date.UTC(1899, 0, 1); t < Date.UTC(2041, 0, 1); t += 37 * DAY + 4321000) instants.push(t)
const texts = ['01.01.0001', '31.12.9999', '02.01.0001', '30.12.9999', '01.01.1900', '29.02.2000', '15.06.2024', '01.11.2015']
const dateParams = [{ mode: 'dd/mm/yyyy', separator: '.' }, { mode: 'mm/dd/yyyy', separator: '/' }, { mode: 'yyyy/mm/dd', separator: '-' }]
const dateTimeParams = { dateMode: 'dd/mm/yyyy', timeMode: 'HH:MM:SS.MSS' }

let checked = 0
const differ = []
const same = (label, o, r) => {
  checked++
  const want = call(o)
  const got = call(r)
  if (!isDeepStrictEqual(want, got)) differ.push(`${label}: Maskito ${JSON.stringify(want)}, port ${JSON.stringify(got)}`)
}
const loadedIn = process.env.TZ
for (const zone of ZONES) {
  if (zone === null) delete process.env.TZ
  else process.env.TZ = zone
  const z = zone === null ? '(unset)' : JSON.stringify(zone)
  for (const t of instants) {
    for (const p of dateParams) same(`${z} stringifyDate(${t})`, () => orig.stringifyDate(new Date(t), p), () => port.stringifyDate(new Date(t), p))
    same(`${z} stringifyDateTime(${t})`, () => orig.stringifyDateTime(new Date(t), dateTimeParams), () => port.stringifyDateTime(new Date(t), dateTimeParams))
  }
  for (const text of texts) {
    for (const p of dateParams.slice(0, 1)) {
      same(`${z} parseDate(${text})`, () => orig.parseDate(text, p), () => port.parseDate(text, p))
      same(`${z} transform(date, ${text})`, () => orig.transform({ kind: 'date', params: p }, text), () => port.transform({ kind: 'date', params: p }, text))
    }
    same(`${z} parseDateTime(${text})`, () => orig.parseDateTime(`${text}, 00:00:00.000`, dateTimeParams), () => port.parseDateTime(`${text}, 00:00:00.000`, dateTimeParams))
  }
}
console.log(`loaded in TZ=${loadedIn ?? '(unset)'}: ${checked} calls in ${ZONES.length} zones, ${differ.length} differ`)
for (const line of differ.slice(0, 20)) console.log(line)
process.exitCode = differ.length || !checked ? 1 : 0
