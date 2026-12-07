# one

A terminal coding agent with the smallest possible model-facing surface:

- **one tool**: `bash`
- **one short system prompt**: it describes the environment and prescribes nothing
- **one file the model owns**: its own transcript, which it can edit to manage its context

There is no auto-compaction, no tool zoo and no rulebook. After every turn the model sees a meter line (context used /
window, tokens, cached share, cost, time). It decides for itself when to trim, summarise or drop its context, using
`sed`, `jq`, `grep` or whatever it likes on `transcript.jsonl`. The harness adopts the edited file before the next
call. It repairs what it safely can, reverts if the API rejects the result, and tells the model what happened.

> ## ⚠ No sandbox
>
> `one` runs every command the model chooses **as you, in your working directory, with your permissions and
> environment**. There is no sandbox, no permission prompt and no confirmation step. A model can delete files, push
> to remotes, or spend money through any CLI you are logged into.
>
> Run it only on machines and directories you are prepared to lose, or inside a container or VM you set up yourself.

## Install

```sh
cargo install --path crates/one-cli      # installs the `one` binary
```

Rust 1.90 or newer is required.

## Sign in

```sh
one login chatgpt        # Sign in with ChatGPT: uses your ChatGPT plan, opens the browser
one login openai         # or store an API key (openai, anthropic, gemini, deepseek, zai, zai-coding,
                         #   moonshot, openrouter, opencode, opencode-go)
```

Environment variables also work: `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY`, `DEEPSEEK_API_KEY`,
`ZAI_API_KEY`, `MOONSHOT_API_KEY`, `OPENROUTER_API_KEY`, `OPENCODE_API_KEY`. Credentials are stored in
`~/.config/one/auth.json` (mode 0600).

## Use

```sh
one                          # full-screen TUI
one -p "fix the flaky test"  # headless: progress on stderr, final reply on stdout
one -c                       # continue the last session in this directory
one --resume 20261207        # resume a session by id prefix
one -m gpt-6.2-sol --provider chatgpt
one models [provider]        # list models (models.dev, or your plan's list)
one sessions [--all]
one export [id] [--html]     # write a session as Markdown or HTML
```

In the TUI:

| Key | |
|---|---|
| `enter` | send; while the model works, messages are queued and delivered before its next step |
| `shift+enter` / `alt+enter` / `ctrl+j` | new line |
| `esc` | interrupt the turn (kills the running command, keeps the transcript valid) |
| `ctrl+o` / `ctrl+t` | expand tool output / show full reasoning |
| `ctrl+e` | diff of the last context edit |
| `pgup` `pgdn` · wheel | scroll |

Slash commands: `/model`, `/new`, `/resume`, `/undo`, `/export [html]`, `/login`, `/cost`, `/diff`, `/help`, `/quit`.

## How the context works

Every session lives in `~/.local/share/one/sessions/<id>/`:

```
transcript.jsonl   the model's context: one message per line, provider-neutral
outputs/<n>.txt    full output of each bash call (the model gets a middle-truncated copy)
meta.json          provider, model, counters, cost
journal.jsonl      every event, for debugging
.history/          every accepted transcript version (undo, diffs)
```

```jsonc
{"role":"user","id":1,"text":"fix the flaky test in parser"}
{"role":"reasoning","id":2,"summary":"Looking for the test…","opaque":{"provider":"openai","model":"…","data":"…"}}
{"role":"assistant","id":3,"text":"","calls":[{"id":"c1","command":"cargo test parser","description":"Run parser tests"}]}
{"role":"tool","id":4,"call_id":"c1","text":"…\n[exit 101, 4.1s]"}
{"role":"note","id":5,"text":"[one] turn 1 · context 3.1k / 400k · in 3.1k (0% cached) · out 210 · plan · 9s"}
```

Before each model call the harness checks the file. If it changed:

- lines that don't parse → the edit is rejected, the previous version is used, and a note says which line and why;
- a call without a result gets a stub result, and a result without a call is dropped;
- edits made by the model's own command mid-turn are adopted, with the turn's in-flight messages re-appended;
- if the API rejects the edited transcript, the harness reverts to the last version the API accepted, retries, and
  says so in a note. If the API rejects reasoning blobs (for example after a model switch), the reasoning lines are
  removed and the call is retried.

## Providers

| Adapter | Providers |
|---|---|
| OpenAI Responses | OpenAI (API key), ChatGPT plan (Sign in with ChatGPT) |
| Anthropic Messages | Anthropic (API key only; Claude subscription tokens are not supported) |
| Gemini | Google AI Studio |
| Chat Completions | DeepSeek, Z.ai GLM (+ coding plan), Moonshot Kimi, OpenRouter, OpenCode Zen, OpenCode Go, any compatible endpoint |

Model lists, context windows and prices come from [models.dev](https://models.dev). Any OpenAI-compatible endpoint can
be added in `~/.config/one/config.toml`:

```toml
provider = "chatgpt"          # default provider
model = "gpt-6.2-sol"         # default model
effort = "high"               # reasoning effort, passed to providers that take one
bash_timeout_s = 120
output_limit = 40000          # characters of tool output the model sees (middle-truncated)

[[providers]]
id = "local"
api = "chat"                  # chat | responses | anthropic | gemini
base_url = "http://localhost:8080/v1"
key_env = "LOCAL_API_KEY"
models = ["qwen-coder"]
```

`~/.config/one/prompt.md` replaces the built-in system prompt (`{transcript}` and `{outputs}` are filled in).

## Benchmark

`scripts/bench.sh` runs the tasks in `bench/tasks/` twice: once normally and once with transcript editing turned off.
It records pass/fail, turns, tokens and cost for each run.

```sh
scripts/bench.sh --runs 3 --provider chatgpt
```

## Development

```sh
cargo test              # offline: mock provider, SSE fixtures, local HTTP server
cargo clippy --all-targets
cargo run -- --demo     # TUI with a scripted model, no provider needed
```

Crates: `one-core` (loop, transcript, bash, meter, sessions), `one-providers` (adapters, registry, models.dev),
`one-auth` (keys, ChatGPT OAuth), `one-tui` (ratatui UI; all styling in `theme.rs`), `one-cli` (the binary).

The idea comes from [microsoft/FreeHand](https://github.com/microsoft/FreeHand). `one` is an independent
implementation.
