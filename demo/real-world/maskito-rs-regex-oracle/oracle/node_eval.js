// The Node side of the differential test: reads cases (JSON lines) and
// writes, per case, the result line `examples/oracle.rs` writes for jsre.
//
//   node oracle/node_eval.js < cases.jsonl > node.jsonl
//
// Strings are arrays of UTF-16 code units so that lone surrogates survive.
'use strict';

const readline = require('readline');

const fromUnits = (a) => {
  let s = '';
  for (let i = 0; i < a.length; i += 4096) s += String.fromCharCode.apply(null, a.slice(i, i + 4096));
  return s;
};
const toUnits = (s) => {
  const a = new Array(s.length);
  for (let i = 0; i < s.length; i++) a[i] = s.charCodeAt(i);
  return a;
};
const errJson = (e) => ({ err: [e.constructor.name, String(e.message).toWellFormed()] });

// A match with positions: `re` has the `d` flag.
function posMatch(m) {
  if (m === null) return null;
  const c = [];
  for (let i = 0; i < m.length; i++) c.push(m.indices[i] === undefined ? null : [m.indices[i][0], m.indices[i][1]]);
  let g = null;
  if (m.indices.groups !== undefined) {
    g = Object.entries(m.indices.groups).map(([k, v]) => [toUnits(k), v === undefined ? null : [v[0], v[1]]]);
  }
  return { i: m.index, c, g };
}

// A match with texts.
function strMatch(index, caps, groups) {
  const c = caps.map((x) => (x === undefined ? null : toUnits(x)));
  let g = null;
  if (groups !== undefined) g = Object.entries(groups).map(([k, v]) => [toUnits(k), v === undefined ? null : toUnits(v)]);
  return { i: index, c, g };
}

// String patterns (gen.js str).
function runStrCase(c) {
  const s = fromUnits(c.s);
  const tpls = c.tpl.map(fromUnits);
  const str = c.pats.map((units) => {
    const pat = fromUnits(units);
    const calls = [];
    const replacedFn = s.replace(pat, (m, offset) => {
      calls.push([toUnits(m), offset]);
      return '<' + offset + '>';
    });
    return {
      replace: tpls.map((t) => toUnits(s.replace(pat, t))),
      replaceAll: tpls.map((t) => toUnits(s.replaceAll(pat, t))),
      replaceFn: [toUnits(replacedFn), calls],
      split: [undefined, 0, 1, 2, 5].map((lim) => s.split(pat, lim).map(toUnits)),
    };
  });
  return { id: c.id, str };
}

// Every match of a global expression over all code units, and over the
// Latin-1 units only (gen.js classes).
let scanInputs = null;
function runScanCase(c) {
  if (scanInputs === null) {
    const all = Array.from({ length: 0x10000 }, (_, i) => i);
    scanInputs = [fromUnits(all), fromUnits(all.slice(0, 0x100))];
  }
  let re;
  try {
    re = new RegExp(fromUnits(c.p), c.f);
  } catch (e) {
    return { id: c.id, ...errJson(e) };
  }
  const scan = scanInputs.map((s) => {
    re.lastIndex = 0;
    const out = [];
    let m;
    while ((m = re.exec(s)) !== null) {
      out.push(m.index);
      if (m[0].length === 0) re.lastIndex++;
    }
    return out;
  });
  return { id: c.id, scan };
}

function runCase(c) {
  if (c.mode === 'str') return runStrCase(c);
  if (c.mode === 'scan') return runScanCase(c);
  const p = fromUnits(c.p);
  const mode = c.mode || 'full';
  let re;
  try {
    re = new RegExp(p, c.f);
  } catch (e) {
    return { id: c.id, ...errJson(e) };
  }
  const out = { id: c.id, src: toUnits(re.source), flags: re.flags };
  if (mode === 'compile') return out;
  const dre = c.f.includes('d') ? new RegExp(p, c.f) : new RegExp(p, c.f + 'd');
  const lis = c.li || [0];
  const li0 = lis[0];
  const tpls = (c.tpl || []).map(fromUnits);
  out.res = [];
  for (const input of c.inputs) {
    const s = fromUnits(input);
    const r = {};
    r.exec = lis.map((li) => {
      dre.lastIndex = li;
      try {
        const m = dre.exec(s);
        return [posMatch(m), dre.lastIndex];
      } catch (e) {
        return errJson(e);
      }
    });
    if (mode === 'full') fullOps(re, dre, s, lis, li0, tpls, r);
    out.res.push(r);
  }
  if (c.twin) {
    // The same pattern with its flags applied by hand (see gen.js dense).
    const t = runCase({ id: c.id, p: c.twin.p, f: c.twin.f, inputs: c.inputs, li: c.li, tpl: c.tpl, mode: c.mode });
    out.twin = t.err ? { err: t.err } : { res: t.res };
  }
  return out;
}

function fullOps(re, dre, s, lis, li0, tpls, r) {
  if (re.global || re.sticky) {
    dre.lastIndex = 0;
    r.iter = [];
    for (let k = 0; k < 4; k++) {
      try {
        const m = dre.exec(s);
        r.iter.push([posMatch(m), dre.lastIndex]);
        if (m === null) break;
      } catch (e) {
        r.iter.push(errJson(e));
        break;
      }
    }
  }
  re.lastIndex = lis[1 % lis.length];
  try {
    const t = re.test(s);
    r.test = [t, re.lastIndex];
  } catch (e) {
    r.test = errJson(e);
  }

  r.replace = tpls.map((t) => {
    re.lastIndex = li0;
    try {
      const v = s.replace(re, t);
      return [toUnits(v), re.lastIndex];
    } catch (e) {
      return errJson(e);
    }
  });
  r.replaceAll = tpls.map((t) => {
    re.lastIndex = li0;
    try {
      const v = s.replaceAll(re, t);
      return [toUnits(v), re.lastIndex];
    } catch (e) {
      return errJson(e);
    }
  });

  re.lastIndex = li0;
  const calls = [];
  try {
    const replaced = s.replace(re, (...args) => {
      const last = args[args.length - 1];
      const hasGroups = typeof last !== 'string';
      const groups = hasGroups ? last : undefined;
      const n = args.length - (hasGroups ? 3 : 2);
      const caps = args.slice(0, n);
      const offset = args[n];
      calls.push(strMatch(offset, caps, groups));
      return '<' + offset + '>';
    });
    r.replaceFn = [toUnits(replaced), calls, re.lastIndex];
  } catch (e) {
    r.replaceFn = errJson(e);
  }

  re.lastIndex = li0;
  let mv;
  try {
    const m = s.match(re);
    if (m === null) mv = null;
    else if (re.global) mv = { a: m.map(toUnits) };
    else mv = { s: strMatch(m.index, Array.from(m), m.groups) };
  } catch (e) {
    mv = errJson(e);
  }
  r.match = [mv, re.lastIndex];

  re.lastIndex = li0;
  let ma;
  try {
    ma = Array.from(s.matchAll(re), (m) => strMatch(m.index, Array.from(m), m.groups));
  } catch (e) {
    ma = errJson(e);
  }
  r.matchAll = [ma, re.lastIndex];

  re.lastIndex = li0;
  let sr;
  try {
    sr = s.search(re);
  } catch (e) {
    sr = errJson(e);
  }
  r.search = [sr, re.lastIndex];

  r.split = [undefined, 0, 1, 2, 3].map((lim) => {
    re.lastIndex = li0;
    try {
      const parts = s.split(re, lim);
      return [parts.map((x) => (x === undefined ? null : toUnits(x))), re.lastIndex];
    } catch (e) {
      return errJson(e);
    }
  });
}

module.exports = { runCase, fromUnits, toUnits };

if (require.main === module) {
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  const outBuf = [];
  rl.on('line', (line) => {
    if (!line.trim()) return;
    const c = JSON.parse(line);
    outBuf.push(JSON.stringify(runCase(c)));
    if (outBuf.length >= 1000) {
      process.stdout.write(outBuf.join('\n') + '\n');
      outBuf.length = 0;
    }
  });
  rl.on('close', () => {
    if (outBuf.length) process.stdout.write(outBuf.join('\n') + '\n');
  });
}
