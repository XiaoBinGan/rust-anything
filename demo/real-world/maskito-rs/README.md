# maskito-rs

[Maskito](https://github.com/taiga-family/maskito) (Apache-2.0, `@maskito/core` and `@maskito/kit`
at commit `5bb93e4`) ported to Rust with rust-anything, bridged with napi-rs. The case study is in
[`docs/real-world.md`](../../../docs/real-world.md#maskito).

Maskito formats what people type into text fields: numbers with separators, dates, times, date
ranges, date-times and fixed patterns. Its options are objects full of closures and `RegExp`s, which
no bridge carries, so `adapter/maskito.ts` describes a mask as data (`{kind: 'number', params}`, or
a pattern of fixed characters and regex sources), builds the options with Maskito's own generators
and calls Maskito's own `maskitoTransform` and the kit's parse and stringify helpers. The crate
ports that file and everything it reaches in `projects/core` and `projects/kit`.

| Path | What it is |
| --- | --- |
| `src/port.rs`, `src/port/` | the port: `maskitoTransform`, the date, date range, date-time, number, time and pattern masks with their pre- and postprocessors, and the parse and stringify helpers |
| `src/port/jsre/` | a JS regular expression engine written for this port (Maskito builds regexes from user params, so the port needs V8's semantics, not Rust's); vendored as a module because `gate` refuses path dependencies |
| `src/lib.rs`, `src/js.rs`, `src/wire.rs`, `index.cjs` | the bindings `rust-anything bridge` generated, with the `TransformBatch` class (`--batch transform:value`) |
| `adapter/maskito.ts` | the unit that was bridged, recorded and ported; copied to `projects/rust-adapter/src/` of the checkout |
| `adapter/curated-inputs.mjs` | prints the `--inputs` lines: the masks Maskito's documentation shows, with the values people type into them and every caret and selection a field can have |
| `cases.jsonl.gz`, `recorded-from.json` | the 16,256 recorded cases and what they were recorded from |
| `scripts/prepare.sh` | builds the tree the crate was recorded and checked in, and writes `curated-inputs.jsonl` |
| `bench/bench.mjs` | Maskito against the port, per call and in batches; every row first checks both give the same results |
| `examples/prof.rs` | times the port's functions without the JS crossing |

## Rerun

Needs Node 24.16 or later on PATH (Maskito's `engines`; its `npm ci` refuses older ones), rust-anything
and a Rust toolchain.

```sh
scripts/prepare.sh /tmp/maskito          # clone at 5bb93e4, npm ci, adapter, bundle, this crate
cd /tmp/maskito
export TZ=UTC                            # the port reads local time as UTC (below)
rust-anything build rust/maskito-rs
rust-anything diff rust/maskito-rs
rust-anything gate rust/maskito-rs
node rust/maskito-rs/bench/bench.mjs .
```

To record again, from the same folder (about 5 seconds; `record` reads Maskito's TypeScript
through the tsconfig `paths` of the checkout):

```sh
rust-anything record rust/maskito-rs --messages --inputs rust/maskito-rs/curated-inputs.jsonl
```

The fingerprint in `recorded-from.json` covers the adapter and the 175 files of `projects/core`
and `projects/kit` it imports. `bench/bench.mjs` times the original as an app ships it: the adapter
bundled by esbuild (`projects/rust-adapter/dist/maskito.mjs`, made by `prepare.sh`).

## Limits

- **Time zone.** Maskito reads and writes dates in local time. The port reads them as UTC: the
  cases were recorded, and the port matches them, with `TZ=UTC`. In another time zone
  `parseDate`, `parseDateTime`, `stringifyDate` and `stringifyDateTime` give other results than
  Maskito, and nothing refuses the call.
- **Not ported.** `@maskito/phone` (libphonenumber-js), the DOM side (`Maskito` on an element, the
  plugins, the Angular, React and Vue bindings), and `locale` params, which come from V8's ICU
  data: the adapter refuses them, and so does the port.
- **Regexes.** The engine covers what Maskito builds: patterns without the `u` and `v` flags, flags
  from `gimsy`. The adapter refuses other flags. Against V8 it was checked on 657,180 generated
  cases with 0 differences ([`../maskito-rs-regex-oracle`](../maskito-rs-regex-oracle), whose
  library is `src/port/jsre/mod.rs`). Where it still differs, a user's pattern mask could notice:
  inside a modifier group (`(?i:...)`) the engine follows the specification where V8 13.6 does not
  (29 of 73,838 generated cases with one), the two run out of backtracking stack at different input
  lengths (millions of units), and V8 refuses to compile about 6,000 alternatives in a row where the
  engine runs them. The top of `src/port/jsre/mod.rs` lists each with examples.
- **Slower calls.** One call at a time, some calls are slower than Maskito (two runs, numbers in
  [`docs/real-world.md`](../../../docs/real-world.md#maskito)): `transform` with a phone pattern
  (0.55x and 0.54x; building the mask from its spec is most of a call, and a batch builds it once)
  and `parseDate` (0.59x and 0.61x), and on their recorded cases `parseDateTime` and
  `stringifyDate` too. A `Date` crosses the bridge as JSON text, about 1.5 µs each.
  `rust-anything bench` advises switching on the six faster functions only.
