// Runs cases through Node and through jsre (examples/oracle.rs) and reports
// every case whose results differ.
//
//   node oracle/diff.js <cases.jsonl> [--jobs 3] [--chunk 1500] [--timeout 120] [--out disagreements.jsonl]
//
// Cases run in chunks, in parallel; a chunk that times out on either side is
// split until the slow case is found, and that case is reported as a timeout.
'use strict';

const fs = require('fs');
const os = require('os');
const path = require('path');
const util = require('util');
const { spawn } = require('child_process');

const ROOT = path.resolve(__dirname, '..');
// JSRE_ORACLE names another build of the example (one with overflow checks).
const RUST = process.env.JSRE_ORACLE || path.join(ROOT, 'target/release/examples/oracle');
const NODE_EVAL = path.join(__dirname, 'node_eval.js');

function parseArgs() {
  const args = process.argv.slice(2);
  const opt = { jobs: 3, chunk: 1500, timeout: 120, out: null, file: null };
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === '--jobs') opt.jobs = Number(args[++i]);
    else if (a === '--chunk') opt.chunk = Number(args[++i]);
    else if (a === '--timeout') opt.timeout = Number(args[++i]);
    else if (a === '--out') opt.out = args[++i];
    else opt.file = a;
  }
  return opt;
}

function run(cmd, argv, input, timeoutSec) {
  return new Promise((resolve) => {
    const child = spawn(cmd, argv, { stdio: ['pipe', 'pipe', 'pipe'] });
    const out = [];
    const err = [];
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      child.kill('SIGKILL');
    }, timeoutSec * 1000);
    child.stdout.on('data', (d) => out.push(d));
    child.stderr.on('data', (d) => err.push(d));
    child.on('close', (code) => {
      clearTimeout(timer);
      resolve({ code, timedOut, stdout: Buffer.concat(out).toString('utf8'), stderr: Buffer.concat(err).toString('utf8') });
    });
    child.stdin.on('error', () => {});
    child.stdin.end(input);
  });
}

function parseLines(text) {
  const map = new Map();
  for (const line of text.split('\n')) {
    if (!line.trim()) continue;
    const v = JSON.parse(line);
    map.set(v.id, v);
  }
  return map;
}

async function evalChunk(lines, opt, stats, report) {
  const input = lines.join('\n') + '\n';
  const [n, r] = await Promise.all([
    run(process.execPath, ['--stack-size=984', NODE_EVAL], input, opt.timeout),
    run(RUST, ['cases'], input, opt.timeout),
  ]);
  const failed = n.timedOut || r.timedOut || n.code !== 0 || r.code !== 0;
  if (failed) {
    if (lines.length === 1) {
      const c = JSON.parse(lines[0]);
      const what = `${n.timedOut ? 'node timeout ' : ''}${r.timedOut ? 'rust timeout ' : ''}${
        !n.timedOut && n.code !== 0 ? 'node exit ' + n.code + ' ' : ''
      }${!r.timedOut && r.code !== 0 ? 'rust exit ' + r.code : ''}`.trim();
      stats.failed++;
      report({ id: c.id, kind: 'run-failure', what, case: c, nodeErr: n.stderr.slice(0, 500), rustErr: r.stderr.slice(0, 500) });
      return;
    }
    const mid = lines.length >> 1;
    await evalChunk(lines.slice(0, mid), opt, stats, report);
    await evalChunk(lines.slice(mid), opt, stats, report);
    return;
  }
  const nodeRes = parseLines(n.stdout);
  const rustRes = parseLines(r.stdout);
  for (const line of lines) {
    const c = JSON.parse(line);
    stats.cases++;
    const a = nodeRes.get(c.id);
    const b = rustRes.get(c.id);
    if (a === undefined || b === undefined) {
      stats.failed++;
      report({ id: c.id, kind: 'missing', case: c });
      continue;
    }
    if (a.err) stats.errors++;
    if (a.res) stats.inputs += a.res.length;
    // A case with a modifier group carries V8's result for its twin, the
    // pattern with the flags applied by hand (gen.js dense).
    const twin = a.twin;
    delete a.twin;
    if (twin) stats.twins++;
    if (!util.isDeepStrictEqual(a, b)) {
      if (twin && twin.res && b.res && util.isDeepStrictEqual(twin.res, b.res)) {
        stats.v8ModifierBug++;
        report({ id: c.id, kind: 'v8-modifier-bug', case: c, node: a, rust: b });
      } else {
        stats.diff++;
        report({ id: c.id, kind: 'diff', case: c, node: a, rust: b, twin });
      }
    } else if (twin && !(twin.res && a.res && util.isDeepStrictEqual(twin.res, a.res))) {
      stats.twinDiff++;
      report({ id: c.id, kind: 'twin-differs', case: c, node: a, twin });
    }
  }
}

async function main() {
  const opt = parseArgs();
  if (!opt.file) {
    process.stderr.write('usage: diff.js <cases.jsonl> [--jobs n] [--chunk n] [--timeout s] [--out file]\n');
    process.exit(2);
  }
  const lines = fs.readFileSync(opt.file, 'utf8').split('\n').filter((l) => l.trim());
  const chunks = [];
  for (let i = 0; i < lines.length; i += opt.chunk) chunks.push(lines.slice(i, i + opt.chunk));
  const stats = { cases: 0, inputs: 0, errors: 0, diff: 0, failed: 0, twins: 0, v8ModifierBug: 0, twinDiff: 0 };
  const outPath = opt.out || path.join(os.tmpdir(), 'jsre-disagreements.jsonl');
  const outFd = fs.openSync(outPath, 'w');
  const report = (r) => fs.writeSync(outFd, JSON.stringify(r) + '\n');
  let next = 0;
  let done = 0;
  const started = Date.now();
  async function worker() {
    while (next < chunks.length) {
      const k = next++;
      await evalChunk(chunks[k], opt, stats, report);
      done++;
      if (done % 10 === 0 || done === chunks.length) {
        process.stderr.write(
          `  ${done}/${chunks.length} chunks, ${stats.cases} cases, ${stats.diff} differ, ${stats.failed} failed, ${(
            (Date.now() - started) /
            1000
          ).toFixed(0)}s\n`,
        );
      }
    }
  }
  await Promise.all(Array.from({ length: opt.jobs }, worker));
  fs.closeSync(outFd);
  const summary = { file: opt.file, ...stats, seconds: Math.round((Date.now() - started) / 1000), disagreements: outPath };
  console.log(JSON.stringify(summary));
}

main();
