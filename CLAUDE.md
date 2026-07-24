# cclient7 — project notes for agents

A terminal assistant for the Anthropic API. Rust, blocking I/O + OS threads,
three dependencies (`ureq`, `serde_json`, `crossterm`), one required credential
(`ANTHROPIC_API_KEY`).

## Build & test

```bash
cargo test                    # all tests, colocated with the code
cargo clippy --all-targets    # must be clean
cargo fmt                     # default rustfmt settings
cargo build --release
./target/release/cc7 --demo   # preview the rendering, no key or network needed
```

`--demo` is the fastest way to eyeball a rendering change.

## Layout

- `src/cli.rs` — argument parsing and startup
- `src/repl.rs` — the interactive loop, slash commands, and the terminal
  `Observer` implementation
- `src/agent.rs` — the request/tool loop; owns no terminal code
- `src/api/` — `client` (HTTP + SSE), `types` (wire types + stream assembly),
  `models` (dynamic `/v1/models` discovery, disk cache, price estimates)
- `src/tools/` — `sandbox` (path confinement), `fs`, `search`, `shell`,
  `regex` (in-tree engine), and `mod.rs` (registry + parallel executor)
- `src/ui/` — `theme`, `ascii` (block font + generative art), `markdown`
  (streaming renderer), `highlight`, `chrome`, `term` (raw mode + spinner),
  `input` (line editor), `art_cmd`

## Conventions

- **Never send unsupported parameters.** `temperature`, `top_p`, `top_k`, and
  `budget_tokens` are 400s on current models — `agent.rs` never emits them.
  Adaptive thinking and `output_config.effort` are gated on the model's own
  capability tree (`ModelInfo::supports`), not on a hard-coded list.
- **Content blocks stay opaque.** History is `Vec<serde_json::Value>` so
  signatures and unknown block types round-trip verbatim. Do not introduce a
  typed content enum.
- **No model list in the source.** Everything but the price table comes from
  `/v1/models` at runtime. If you add a model family, add it to `PRICES` in
  `api/models.rs` and to `RANK` in `pick_default` — nothing else.
- **The system prompt must be byte-stable.** It sits at the front of the cached
  prefix; a timestamp or session id there invalidates the cache on every turn.
  `the_system_prompt_is_byte_stable_across_calls` guards this.
- **Cache breakpoints: at most four.** One on the system block (which also
  covers the tool schema, since tools render first), one on the latest turn.
  `breakpoint_count_stays_within_the_api_limit` guards this.
- **Rendering functions return `String`; they do not print.** Printing goes
  through `Term::print`, which serialises access and translates newlines for
  raw mode.
- **Anything that renders must fit its width.** Several tests assert no line
  exceeds the terminal width at 10, 20, 40, 80, 200 columns. Add a width case
  when you add a rendered component.
- **Both matchers are bounded.** The regex engine has a step budget and the
  glob matcher uses the two-pointer algorithm. Catastrophic backtracking must
  degrade to "no match", never to a wedged UI.
- **Tools fail closed.** A tool the registry cannot classify is treated as
  mutating. Filesystem tools resolve through `Sandbox` — never touch a
  model-supplied path directly.

## Model defaults

Default model is the most capable one the key can reach, ranked in
`models::pick_default`; override with `CCLIENT7_MODEL` or `-m`. Default effort
is the strongest level the model supports, preferring `xhigh` (the sweet spot
for agentic and coding work).
