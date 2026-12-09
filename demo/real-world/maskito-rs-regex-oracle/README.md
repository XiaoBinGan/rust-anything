# maskito-rs regex oracle

The differential test of the JS regular expression engine that
[`maskito-rs`](../maskito-rs) carries in `src/port/jsre/`. Maskito builds regexes from user params,
so the port needs V8's regex semantics, and a second agent wrote this engine for it. This crate
is that engine and nothing else: its library is `../maskito-rs/src/port/jsre/mod.rs` itself, so
what is tested here is exactly what the port runs. The engine's documentation, including its
differences from V8, is the top of that file.

| Path | What it is |
| --- | --- |
| `oracle/gen.js` | case generators: `fixed` (hand-written cases for every feature), `maskito` (every regex of Maskito's core and kit, and the ones it builds at run time), `random`, `dense`, `str`, `classes` |
| `oracle/node_eval.js`, `examples/oracle.rs` | the Node and the Rust evaluator: `exec`, `test`, `lastIndex`, `replace`, `replaceAll`, `match`, `matchAll`, `search`, `split`, errors and messages |
| `oracle/diff.js` | runs both on a case file and writes every case whose results differ |
| `oracle/bmp.js`, `oracle/cmp-bmp.js` | case-insensitive matching of every UTF-16 code unit, both sides |
| `oracle/gen_tables.js` | regenerates the engine's `unicode_tables.rs` from the running V8, checking it against what `/c/i` matches for every code unit |
| `oracle/run-all.sh` | every generator of the published run, in order |
| `examples/speed.rs`, `oracle/bench.js` | the calls Maskito's masks make most often, timed in Rust and in Node |

## Rerun

Needs Node 24 (the published run used 24.22.3, V8 13.6) and a Rust toolchain. The `maskito`
generator reads Maskito's sources with its TypeScript: point `MASKITO` at a checkout that
`../maskito-rs/scripts/prepare.sh` made.

```sh
cargo test --release                              # the engine's own tests
cargo build --release --example oracle
node oracle/gen.js random 20000 1 > /tmp/r1.jsonl
node oracle/diff.js /tmp/r1.jsonl --out /tmp/r1.dis.jsonl
mkdir /tmp/oracle && MASKITO=/tmp/maskito oracle/run-all.sh /tmp/oracle
```

`diff.js` prints one summary line per file: `diff` and `failed` must be 0. A case with a modifier
group (`(?i:...)`) also carries V8's result for the same pattern with the flags written out by
hand; where V8 disagrees with itself that way and the engine agrees with the second result, the case
counts under `v8ModifierBug`, not `diff`. `JSRE_ORACLE=<path>` runs another build of
`examples/oracle` (one with overflow checks, for instance).

To compare case folding:

```sh
node oracle/bmp.js > /tmp/node-bmp.jsonl
target/release/examples/oracle bmp > /tmp/rust-bmp.jsonl
node oracle/cmp-bmp.js /tmp/node-bmp.jsonl /tmp/rust-bmp.jsonl
```

## Published run

On 2026-12-07, Node 24.22.3, Linux x86_64: the 33 files of `run-all.sh` (`fixed`, `maskito`, 15
`random`, 12 `dense`, 2 `str`, 2 `classes`) hold 657,180 cases and 1,226,302 inputs, with 0
differences and 0 failures in a release build, and the same with overflow checks on, with no panic.
Of the 73,838 cases with a modifier group, 29 counted under `v8ModifierBug`; in the other 73,809,
V8's two results and the engine's agree. Case folding: 65,536 code units, 0 differ. After the engine was copied into
`maskito-rs`, this crate's `fixed` (1,540 cases), `maskito` (9,640) and `random 20000 1` (20,000)
gave 0 differences against the copy, and case folding agreed on all 65,536 code units.
