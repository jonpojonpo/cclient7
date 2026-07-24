# cclient7

A terminal assistant for the Anthropic API. Rust, blocking I/O, three
dependencies, one required credential.

```
████  ████ █     █████ █████ █   █ █████ █████
█     █     █       █   █     ██  █   █      █
█     █     █       █   ████  █ █ █   █     █
█     █     █       █   █     █  ██   █    █
 ████  ████ █████ █████ █████ █   █   █    █
```

```sh
export ANTHROPIC_API_KEY=sk-ant-...
cargo build --release
./target/release/cc7
```

That is the whole setup. There is no config file to write, no model list to
maintain, and nothing else to set.

## What it does

- **Streams markdown as it arrives.** Headings, lists, task boxes, tables,
  blockquotes, links, and syntax-highlighted code fences — rendered
  incrementally, not after the message completes.
- **Runs tools.** `read`, `write`, `edit`, `ls`, `glob`, `grep`, `bash`.
  Read-only calls run in parallel; writes and shell commands are serialised and
  gated behind an approval prompt.
- **Pulls its model list from the API.** `GET /v1/models` at runtime, cached for
  a day on disk. Context windows, output caps, and per-model effort levels come
  from the same response, so a model released after this binary was built shows
  up in `/models` and can be selected without an upgrade.
- **Caches prompts.** One breakpoint on the tool schema plus system prompt, one
  on the latest turn. The status line shows the hit rate, because that is the
  number worth watching in an agent loop.
- **Draws.** `/art` renders plasma fields, Julia and Mandelbrot sets, rule 110,
  flow fields, Truchet tiles, moiré, spirals, Conway's life, and `schizo`,
  which layers three of them and folds the result until it stops making sense.

## Usage

```sh
cc7                          # interactive
cc7 -p "what does this do"   # answer once and exit
cc7 -p "explain src/" > out.md   # piped output is plain markdown, no escapes
cc7 --demo                   # preview the rendering — no key, no network
cc7 --models                 # what your key can actually reach
```

| flag | |
|---|---|
| `-p, --print <prompt>` | one-shot mode |
| `-m, --model <name>` | model id or a prefix — `-m haiku` works |
| `-e, --effort <level>` | `low` … `max`, validated against the model |
| `-t, --theme <name>` | vapor, matrix, ember, ice, mono |
| `-C, --root <dir>` | session root for file tools (default: cwd) |
| `--trust` | run tools without asking |
| `--read-only` | refuse tools that write or run commands |
| `--demo` | preview the rendering and exit |

Slash commands (`/help` lists them): `/model`, `/models`, `/effort`, `/theme`,
`/art`, `/banner`, `/tools`, `/policy`, `/clear`, `/usage`, `/system`, `/quit`.

Keys: `Ctrl-C` interrupts a running response (again on an empty line to quit),
`Ctrl-J` inserts a newline instead of sending, `Ctrl-D` quits, arrows walk
history, and the usual `Ctrl-A/E/U/K/W` motions work.

## Design notes

**Blocking I/O, no async runtime.** The client makes one request at a time and
blocks on the user in between. An async runtime would add startup cost, binary
size, and a colour to every function signature in exchange for concurrency this
program does not have. The one place concurrency is real — parallel read-only
tool calls — uses OS threads.

**Content blocks are opaque JSON.** Conversation history is echoed back to the
API byte for byte: thinking blocks carry signatures, and the API adds block
types over time. A typed enum would silently drop anything it did not know
about and break the next request. Keeping blocks as `serde_json::Value` means an
unknown block round-trips correctly by construction.

**No model list in the source.** The only hard-coded model data is a price
table, because `/v1/models` does not report prices — and it is labelled an
estimate everywhere it surfaces. Everything else is discovered.

**Only supported parameters are sent.** `temperature`, `top_p`, `top_k`, and
`budget_tokens` are rejected outright by current models and are never sent at
all. Adaptive thinking and `effort` are included only when the model's own
capability tree says they are supported.

**Three dependencies**: `ureq` (HTTP), `serde_json`, `crossterm` (terminal).
The regex engine, glob matcher, markdown renderer, syntax highlighter, block
font, and line editor are all in-tree — `src/tools/regex.rs` is 400 lines and
is the reason `grep` takes real patterns rather than substrings.

## Safety

Tool arguments are model output, which means untrusted input.

- Every filesystem tool resolves its path and rejects anything outside the
  session root. Resolution is symlink-aware, including for files that do not
  exist yet, so a symlinked parent directory is not an escape hatch.
- `bash` has a wall-clock timeout and an output cap, and by default asks before
  running. There is deliberately **no blocklist of dangerous commands**:
  substring-matching for `rm -rf` looks like safety while being trivially
  bypassed by any equivalent phrasing. The honest control is the approval
  prompt, which shows the exact command first.
- `edit` refuses an ambiguous match rather than guessing which of several
  identical spans to replace.
- A tool the client cannot classify is treated as mutating — it fails closed.
- Piped mode declines approval prompts, because nothing can answer them.

## Development

```sh
cargo test              # 253 tests, ~0.3s
cargo clippy --all-targets
cargo fmt
```

Tests are colocated with the code they cover. The ones worth knowing about:

- `streaming_in_tiny_chunks_matches_one_shot` — renders the same document at
  chunk sizes 1, 2, 3, 7 and 17 and asserts byte equality with a single-shot
  render. Without it, output would depend on network chunk boundaries.
- `unknown_block_types_round_trip_untouched` — the reason blocks are opaque.
- `pathological_patterns_terminate` / `glob_matching_terminates_on_adversarial_patterns`
  — both matchers are bounded; catastrophic backtracking must not wedge the UI.
- `symlinks_pointing_outside_are_rejected` — the sandbox invariant.
- `large_output_is_capped_without_deadlocking` — a command that fills a pipe
  buffer would deadlock an implementation that waits before reading.
