#!/usr/bin/env node
// What V8 answers for local time, for the `zone_oracle` test of src/port/jdate.rs:
//
//     python3 scripts/tzdata.py zoneinfo64.txt --json > icu.json
//     node scripts/tz-oracle.js icu.json > oracle.jsonl
//     MASKITO_TZ_ORACLE=oracle.jsonl cargo test --release zone_oracle -- --ignored --test-threads=1
//
// Run it with a Node whose ICU carries the same zone data (`process.versions.tz`; Node 24.22.3
// has 2026e), on the machine that runs the test: the `TZ` values that are not ICU IDs are read
// through the C library and /etc/localtime, as ICU reads them there.
//
// Each line is one `TZ` value (`null`: unset) and its probes: `utc` holds [instant, offset in ms],
// `local` holds [local time, instant or null]. The values are every ID ICU knows and the ones in
// `HOST`, which take ICU's other ways in. The instants are each transition and the ms either side,
// the start of the final rule, the transitions of the final rule (found month by month, then
// bisected) up to year 275000, the ends of the time range and 300 random ones; the local times
// are the edges of each gap and repeat, the middle of each, and 300 random ones. Every probe
// starts with V8's offset cache emptied (assigning `process.env.TZ` does that), so what it
// records is ICU's answer: V8's cache can give another one for a while after a period with two
// changes less than 19 days apart, depending on what was asked before.
'use strict';
const fs = require('fs');

const [file, ...wanted] = process.argv.slice(2);
if (!file) {
  console.error('usage: node scripts/tz-oracle.js icu.json [TZ values, (unset) for none...]');
  process.exit(2);
}
const icu = JSON.parse(fs.readFileSync(file, 'utf8'));
if (process.versions.tz !== icu.tz) {
  console.error(`this Node's ICU has tz ${process.versions.tz}, the data is tz ${icu.tz}`);
  process.exit(1);
}

// `TZ` values that are not plain ICU IDs, each for one way ICU reads the host's zone.
const HOST = [
  null, // unset: the link /etc/localtime points through
  '', // empty: ICU's Etc/Unknown
  ':Europe/Berlin', // a colon: the C library's "file follows"
  'posix/Asia/Tokyo', // a folder ICU drops
  'right/Asia/Tokyo',
  'EST5EDT,M3.2.0,M11.1.0', // a POSIX rule is no ID: /etc/localtime again
  'JST-9', // no ICU ID: a fixed zone at the C library's offset
  'GMT+3',
  'UTC0',
  'PST', // three letters ICU knows with another offset than the C library's: the C library's
  'EST', // three letters both know with one offset: ICU's
  '/usr/share/zoneinfo/Europe/Berlin', // a path is an ID to ICU, and not one it knows
  'Nowhere/Special',
];

const MS_DAY = 86400000;
const MAX = 8.64e15;
const BEFORE_UTC = MAX + 30 * MS_DAY;

let tz = null;
const fresh = () => {
  if (tz === null) delete process.env.TZ;
  else process.env.TZ = tz;
};

function daysFromCivil(y, m, d) {
  y -= m <= 2 ? 1 : 0;
  const era = Math.floor(y / 400);
  const yoe = y - era * 400;
  const doy = Math.floor((153 * ((m + 9) % 12) + 2) / 5) + d - 1;
  const doe = yoe * 365 + Math.floor(yoe / 4) - Math.floor(yoe / 100) + doy;
  return era * 146097 + doe - 719468;
}
function civil(days) {
  const z = days + 719468;
  const era = Math.floor(z / 146097);
  const doe = z - era * 146097;
  const yoe = Math.floor((doe - Math.floor(doe / 1460) + Math.floor(doe / 36524) - Math.floor(doe / 146096)) / 365);
  const y = yoe + era * 400;
  const doy = doe - (365 * yoe + Math.floor(yoe / 4) - Math.floor(yoe / 100));
  const mp = Math.floor((5 * doy + 2) / 153);
  const d = doy - Math.floor((153 * mp + 2) / 5) + 1;
  const m = mp < 10 ? mp + 3 : mp - 9;
  return [m <= 2 ? y + 1 : y, m, d];
}

// The offset at an instant, from V8's getters (counted here, as the local time can be past the
// range a Date holds).
function offsetAt(t) {
  fresh();
  const d = new Date(t);
  const local =
    daysFromCivil(d.getFullYear(), d.getMonth() + 1, d.getDate()) * MS_DAY +
    d.getHours() * 3600000 + d.getMinutes() * 60000 + d.getSeconds() * 1000 + d.getMilliseconds();
  return local - t;
}

// The instant of a local time, through the parser: a date-time without an offset is local time,
// and the year is taken as written (`new Date(y, ...)` reads 0-99 as 1900-1999).
const pad = (n, w) => String(n).padStart(w, '0');
function fromLocal(l) {
  const days = Math.floor(l / MS_DAY);
  let ms = l - days * MS_DAY;
  const [y, m, d] = civil(days);
  const h = Math.floor(ms / 3600000);
  ms -= h * 3600000;
  const mi = Math.floor(ms / 60000);
  ms -= mi * 60000;
  const s = Math.floor(ms / 1000);
  ms -= s * 1000;
  const year = y >= 0 && y <= 9999 ? pad(y, 4) : (y < 0 ? '-' : '+') + pad(Math.abs(y), 6);
  fresh();
  const t = new Date(`${year}-${pad(m, 2)}-${pad(d, 2)}T${pad(h, 2)}:${pad(mi, 2)}:${pad(s, 2)}.${pad(ms, 3)}`).getTime();
  return Number.isNaN(t) ? null : t;
}

// xorshift32, seeded from the value, so a run writes the same probes.
let seed = 1;
function rand() {
  seed ^= seed << 13;
  seed >>>= 0;
  seed ^= seed >>> 17;
  seed ^= seed << 5;
  seed >>>= 0;
  return seed / 4294967296;
}
function hash(s) {
  let h = 2166136261;
  for (const c of s) h = Math.imul(h ^ c.charCodeAt(0), 16777619) >>> 0;
  return h || 1;
}

// The changes of offset V8 shows in the given years: month by month, then bisected to the ms.
function changesIn(years) {
  const found = [];
  for (const y of years) {
    let prev = Date.UTC(y, 0, 1) - MS_DAY;
    let prevOff = offsetAt(prev);
    for (let m = 0; m <= 12; m++) {
      const next = Date.UTC(y, m, 1) + (m === 12 ? MS_DAY : 0);
      const nextOff = offsetAt(next);
      if (nextOff !== prevOff) {
        let lo = prev;
        let hi = next;
        while (hi - lo > 1) {
          const mid = Math.floor((lo + hi) / 2);
          if (offsetAt(mid) === prevOff) lo = mid;
          else hi = mid;
        }
        found.push(hi);
      }
      prev = next;
      prevOff = nextOff;
    }
  }
  return found;
}
const range = (from, to) => Array.from({ length: to - from + 1 }, (_, i) => from + i);
const FAR = [2100, 2200, 2400, 3000, 5000, 9999, 10000, 100000, 275000];

function probe(value, zone) {
  tz = value;
  seed = hash(value ?? '(unset)');
  const utc = new Set([0, -1, 1, MAX, -MAX, MAX - 1, -MAX + 1]);
  const local = new Set([0, -1, MAX, -MAX, MAX + 1, -MAX - 1, BEFORE_UTC, -BEFORE_UTC, BEFORE_UTC + 1, -BEFORE_UTC - 1]);
  const around = (t, before, after) => {
    utc.add(t - 1).add(t).add(t + 1);
    for (const l of [t + before - 1, t + before, t + after - 1, t + after, t + Math.round((before + after) / 2)]) {
      local.add(l);
    }
  };
  if (zone) {
    const off = i => {
      const ty = i >= 0 ? zone.types[i] : 0;
      return (zone.offsets[2 * ty] + zone.offsets[2 * ty + 1]) * 1000;
    };
    zone.trans.forEach((s, i) => around(s * 1000, off(i - 1), off(i)));
    if (zone.fin) {
      const year = zone.fin[2];
      const start = Date.UTC(year, 0, 1);
      for (const t of [start - 1, start, start + 1]) {
        utc.add(t);
        local.add(t);
      }
      for (const t of changesIn([...range(year - 1, year + 40), ...FAR])) around(t, offsetAt(t - 1), offsetAt(t));
    }
  } else {
    for (const t of changesIn([...range(1900, 2060), ...FAR])) around(t, offsetAt(t - 1), offsetAt(t));
  }
  for (let i = 0; i < 300; i++) {
    utc.add(Math.round((rand() * 2 - 1) * MAX));
    utc.add(Math.round((rand() * 2 - 1) * 5e12));
    local.add(Math.round((rand() * 2 - 1) * BEFORE_UTC));
    local.add(Math.round((rand() * 2 - 1) * 5e12));
  }
  const out = { tz: value, utc: [], local: [] };
  for (const t of [...utc].sort((a, b) => a - b)) {
    if (Math.abs(t) <= MAX) out.utc.push([t, offsetAt(t)]);
  }
  for (const l of [...local].sort((a, b) => a - b)) out.local.push([l, fromLocal(l)]);
  process.stdout.write(JSON.stringify(out) + '\n');
}

// Arguments after the file pick values (`(unset)` for none).
const chosen = value => !wanted.length || wanted.includes(value ?? '(unset)');
for (const [name, holder] of icu.names) if (chosen(name)) probe(name, icu.zones[holder]);
for (const value of HOST) if (chosen(value)) probe(value, null);
