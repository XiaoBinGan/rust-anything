// Prints `--inputs` lines that put Maskito's date functions on the changes of offset of the time
// zone it runs in (`TZ`), for recording the crate in that zone:
//
//     TZ=America/Sao_Paulo node scripts/zone-edges.mjs > edges.jsonl
//
// It finds the changes from 1900 to 2040 as V8 shows them with its offset cache emptied (day by
// day, then bisected to the ms), and for each one writes the dates and times on either side, in the gap or the repeated
// hour, and at the instants around it: `parseDate` and `transform` with a date mask for the local
// days, `parseDateTime` and `transform` with a date-time mask for the wall times, the stringifiers
// for the instants, and the masks' `min` and `max` at the change itself.
const DAY = 86400000;
const MINUTE = 60000;

// V8 keeps offsets in a cache that can hide a period of less than 19 days (a week of summer
// time); assigning `process.env.TZ` empties it.
const tz = process.env.TZ;
const fresh = () => {
  if (tz === undefined) delete process.env.TZ;
  else process.env.TZ = tz;
};
// The offset at an instant, to the ms (`getTimezoneOffset` gives whole minutes, and the offsets
// of local mean time are not).
const exactOffsetAt = t => {
  fresh();
  const d = new Date(t);
  const wall = Date.UTC(d.getFullYear(), d.getMonth(), d.getDate(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds());
  // Date.UTC reads years 0-99 as 1900-1999; the years here are 1899 and later.
  return wall - t;
};

function changes(from, to) {
  const found = [];
  const end = Date.UTC(to + 1, 0, 1);
  let prev = Date.UTC(from, 0, 1);
  let prevOffset = exactOffsetAt(prev);
  while (prev < end) {
    const next = prev + DAY;
    const nextOffset = exactOffsetAt(next);
    if (nextOffset !== prevOffset) {
      let lo = prev;
      let hi = next;
      while (hi - lo > 1) {
        const mid = Math.floor((lo + hi) / 2);
        if (exactOffsetAt(mid) === prevOffset) lo = mid;
        else hi = mid;
      }
      found.push(hi);
    }
    prev = next;
    prevOffset = nextOffset;
  }
  return found;
}

const pad = (n, w = 2) => String(n).padStart(w, '0');
// The wall clock of a local time value (UTC fields of `t + offset`).
const wallOf = l => {
  const d = new Date(l);
  return {
    y: d.getUTCFullYear(),
    mo: d.getUTCMonth() + 1,
    d: d.getUTCDate(),
    h: d.getUTCHours(),
    mi: d.getUTCMinutes(),
    s: d.getUTCSeconds(),
  };
};
const dateText = w => `${pad(w.d)}.${pad(w.mo)}.${pad(w.y, 4)}`;
const timeText = w => `${pad(w.h)}:${pad(w.mi)}:${pad(w.s)}`;
const iso = t => ({ $date: new Date(t).toISOString() });

const lines = new Set();
const out = (fn, ...args) => lines.add(JSON.stringify({ fn, args }));

for (const t of changes(1900, 2040)) {
  const before = exactOffsetAt(t - 1);
  const after = exactOffsetAt(t);
  // Wall times: where the clock jumps from and to, a minute either side, and the middle.
  const walls = [t + before - MINUTE, t + before, t + after - MINUTE, t + after, t + after + MINUTE];
  walls.push(Math.floor((t + (before + after) / 2) / MINUTE) * MINUTE);
  const days = new Set();
  for (const l of walls) {
    const w = wallOf(l);
    days.add(dateText(w));
    days.add(dateText(wallOf(l - DAY)));
    days.add(dateText(wallOf(l + DAY)));
    const value = `${dateText(w)}, ${timeText(w)}`;
    out('parseDateTime', value, { dateMode: 'dd/mm/yyyy', timeMode: 'HH:MM:SS' });
    out('transform', { kind: 'dateTime', params: { dateMode: 'dd/mm/yyyy', timeMode: 'HH:MM:SS' } }, value);
    out('transform', { kind: 'dateTime', params: { dateMode: 'dd/mm/yyyy', timeMode: 'HH:MM:SS', min: iso(t), max: iso(t + DAY) } }, value);
  }
  for (const day of days) {
    out('parseDate', day, { mode: 'dd/mm/yyyy', separator: '.' });
    out('parseDate', day, { mode: 'dd/mm/yyyy', separator: '.', min: iso(t), max: iso(t + DAY) });
    out('transform', { kind: 'date', params: { mode: 'dd/mm/yyyy', separator: '.', min: iso(t) } }, day);
    out('transform', { kind: 'date', params: { mode: 'dd/mm/yyyy', separator: '.', max: iso(t - 1) } }, day);
  }
  for (const i of [t - DAY, t - 3600000, t - 1, t, t + 1, t + MINUTE, t + 3600000, t + DAY]) {
    out('stringifyDate', iso(i), { mode: 'dd/mm/yyyy', separator: '.' });
    out('stringifyDate', iso(i), { mode: 'dd/mm/yyyy', separator: '.', min: iso(t), max: iso(t + DAY) });
    out('stringifyDateTime', iso(i), { dateMode: 'dd/mm/yyyy', timeMode: 'HH:MM:SS.MSS' });
    out('stringifyDateTime', iso(i), { dateMode: 'dd/mm/yyyy', timeMode: 'HH:MM', min: iso(t), max: iso(t + DAY) });
  }
}
process.stdout.write([...lines].join('\n') + (lines.size ? '\n' : ''));
