# Dopinder

[![coach users](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FAmey-VikramSingh%2Fdopinder%2Fusage%2Fusage%2Fcoach-users.json)](#agents-built-on-it)
[![problems solved](https://img.shields.io/endpoint?url=https%3A%2F%2Fraw.githubusercontent.com%2FAmey-VikramSingh%2Fdopinder%2Fusage%2Fusage%2Fproblems-solved.json)](#agents-built-on-it)
![tests](https://img.shields.io/badge/tests-203%20passing-brightgreen)

**Live demo:** [dopinder-amey.fly.dev](https://dopinder-amey.fly.dev): chat with the coaching-institute front desk (demo data).

A multi-agent engine in Rust, and the AI assistants built on it. Agents are
defined in config files, call tools, remember context, follow guardrails and
run automated workflows, and they reach people through a REST API, a web chat
page and Telegram.

> By [Amey Vikram Singh](https://github.com/Amey-VikramSingh). "Dopinder" is a working name.

## Agents built on it

| Agent | What it does | Status |
|---|---|---|
| **Coding coach** | Telegram bot open to any student, each with their own profile and logs: sends LeetCode's Daily Challenge every morning, reviews submitted solutions (correctness, complexity, edge cases), gives hints one step at a time without giving the answer away, suggests one vetted beginner-friendly open-source issue a day, and sends a weekly progress review | Live; the badges above count its users and problems solved, updated automatically |
| **Coaching-institute front desk** | Answers parents' and students' questions from the institute's FAQ in Hindi, English or Hinglish, hands "which course suits me?" to a counsellor agent, captures leads, and holds replies for staff approval before they go out | Demo, tested live with Gemini |
| **Hindi teacher assistant** | Turns a teacher's free-form request into a question paper and answer key as PDFs, with shuffled sets A-D | On hold |
| **Personal assistant** | Opens apps and files, searches the web, keeps notes and reminders on a Windows PC, asking before anything risky | Paused |

## What the engine does

- **Tool calling:** typed tools with JSON Schema parameters; agents can call other agents as tools (`ask_<agent>`), with a depth limit and the helpers' cost counted.
- **Structured outputs:** answers checked against a JSON Schema, with one automatic corrective retry.
- **Model layer:** Claude (prompt caching, thinking, cost tracking), Gemini, Groq, OpenRouter, Together and local Ollama behind one `Brain` trait; `provider:model` specs, comma-separated for automatic fallback when a model is busy.
- **Memory and retrieval:** per-conversation history; per-person data folders for agents that serve many people (`per_user = true`), so each student's logs stay separate; records the agent saves and reads back (leads, practice logs); keyword (TF-IDF) search over each project's knowledge files, Devanagari-aware.
- **Guardrails:** a risk level on every tool, human confirmation before risky actions, an audit log, least-privilege tools per agent, tool and web output treated as data (prompt-injection defense), per-conversation message and size limits, unguessable session ids, a token-protected API that refuses to listen beyond localhost without a token, private Telegram allowlists, and secrets only in environment variables.
- **Workflows and automation:** config-defined steps (`extract` to JSON, `agent`, `tool`, `approval`, `template`) with `when` conditions; every run is saved after each step, so it can pause for a person and resume after a restart; `schedules/*.toml` run workflows daily or on chosen days, once for everyone or once per person.
- **Channels:** REST API (chat, start workflows, list runs, approve), a demo chat page, and Telegram bots that answer and can message first.
- **Usage numbers:** the running server counts users and solved problems (counts only, never names or chat ids) and pushes them to the `usage` branch every 6 hours; the badges at the top read them.
- **Tests:** 203 automated tests, including end-to-end runs against fake LeetCode, GitHub and Telegram servers and a scripted model.

```
crates/
  engine-core      agent loop, Brain and Tool traits, safety, structured output
  engine-brain     Claude, Gemini/Groq/OpenRouter/Together, Ollama, fallback, pricing
  engine-tools     desktop tools + read-only LeetCode and GitHub tools
  engine-flow      projects from config: agents, workflows, schedules, knowledge, runs
  engine-channels  sessions, REST API + chat page, Telegram, scheduler
  engine-docs      Typst PDFs
  agentkit         CLI: new / check / chat / run / approve / serve
```

A client agent is a folder of config files, not new code:

```toml
# agents/desk.toml
description = "Answers enquiries about the institute"
instructions = "You are the front desk... Only state fees and timings that search_knowledge returns."
knowledge = true
tools = ["save_record"]
agents = ["counsellor"]
```

```
cargo run -p agentkit -- new my-client          # front-desk starter
cargo run -p agentkit -- chat desk -p my-client
cargo run -p agentkit -- serve -p my-client --telegram desk
cargo test --workspace
```

## Hosting

It runs on one small [Fly.io](https://fly.io) machine (shared CPU, 256 MB, Mumbai) with a 1 GB volume:
the coding coach (Telegram bot, daily schedules, usage numbers pushed to the `usage` branch) and the
front-desk demo as a public chat page. On a public server, chat is open to anyone (with per-conversation
limits) while workflows, runs and approvals are locked. See `Dockerfile`, `fly.toml` and `deploy/entrypoint.sh`.

On Windows, `deploy-fly.bat` does all of it in one go (it skips steps already done). By hand:

```
fly launch --copy-config --no-deploy
fly volumes create dopinder_data --size 1 --region bom
fly secrets set GEMINI_API_KEY=... CODING_COACH_BOT_TOKEN=... GITHUB_PUSH_TOKEN=... --stage
fly deploy --ha=false
```

What was built when: [CHANGELOG.md](CHANGELOG.md).

---

# Developer guide

The rest of this file is the detailed guide for running each part on Windows.

## What it can do (Phase 1)

| Ask something like | Tool it uses |
|---|---|
| "what's the time?" | `system_time` |
| "open spotify" / "open vs code" | `open_app` |
| "find my resume and open it" | `find_files` → `open_file` |
| "what's in D:\notes\todo.txt?" | `read_file` |
| "move report.pdf to my Archive folder" | `move_file` (asks first) |
| "search the latest Rust release and summarise it" | `web_search` → `read_webpage` |
| "note: buy milk" / "what's in my notes?" | `add_note`, `list_notes`, `search_notes`, `delete_note` (asks first) |
| "remind me in 20 minutes to call mom" | `set_reminder`, `list_reminders`, `cancel_reminder` |

## Setup (Windows)

1. **Rust**: install from https://rustup.rs (run `rustup-init.exe`, accept the Visual Studio C++ Build Tools).
2. **Ollama**: install from https://ollama.com, then download a model that supports tool calling:
   ```powershell
   ollama pull qwen2.5:7b
   ```
   With 8 GB RAM and no GPU, `qwen2.5:3b` is faster but less reliable. With 16 GB+ RAM or a 12 GB+ GPU, try `qwen2.5:14b`.
3. **Build and run**, from this folder:
   ```powershell
   cargo run --release
   ```
   The first build downloads the dependencies and takes a few minutes.

### Using Claude instead of a local model (optional)

Claude is much smarter than a local model but costs money per request.

1. Create an API key at https://platform.claude.com and store it in an environment variable (never in the config file):
   ```powershell
   setx ANTHROPIC_API_KEY "PASTE-YOUR-KEY-HERE"
   ```
   Then open a new terminal so it picks up the variable.
2. In your config, set `provider = "claude"` under `[brain]`. Model, effort and limits are under `[brain.claude]`.

After each answer Dopinder shows what that turn cost; `/usage` shows the session total.

On first run Dopinder creates its config at `%APPDATA%\Dopinder\dopinder.toml`. Edit it to change the model, safety level, search provider and so on. Every option is explained in [`crates/dopinder/dopinder.example.toml`](crates/dopinder/dopinder.example.toml).

Commands inside Dopinder: `/help`, `/tools`, `/clear`, `/history`, `/model`, `/usage`, `/exit`.

## Teacher papers (Product 1, early)

Makes a practice paper (DPP) and its answer key as PDFs from one request in Hindi, English or Hinglish. Needs [Typst](https://typst.app):

```powershell
winget install Typst.Typst
```

Then, in a new terminal:

```powershell
cargo run -p teacher -- "10th Hindi, संधि, 10 MCQs, medium"
```

The PDFs go to `output\<date-time>\` (`dpp.pdf`, `answer-key.pdf`, plus `paper.json` with the raw questions). Use `--out <folder>` to choose where files go. For much better questions than a small local model, use a hosted model with `--brain`:

| `--brain` | Service | Key variable |
|---|---|---|
| `groq:MODEL` | Groq (free tier, fast open models) | `GROQ_API_KEY` |
| `gemini:MODEL` | Google Gemini (free tier) | `GEMINI_API_KEY` |
| `openrouter:MODEL` | OpenRouter (many models, some free) | `OPENROUTER_API_KEY` |
| `together:MODEL` | Together AI | `TOGETHER_API_KEY` |
| `claude:MODEL` | Anthropic Claude | `ANTHROPIC_API_KEY` |

Give several models separated by commas to fall back when one is busy (free tiers are often overloaded): `--brain gemini:gemini-3.5-flash,gemini:gemini-3.5-flash-lite`.

**Several sets (A–D)** so students sitting together can't copy:

```powershell
cargo run -p teacher -- "10th Hindi, संधि, 10 MCQs" --sets 4 --brain gemini:gemini-3.5-flash,gemini:gemini-3.5-flash-lite
```

You get `dpp-set-A.pdf` … `dpp-set-D.pdf` (same questions, different question order and answer positions, "Set B" printed in the corner) and one `answer-key.pdf` with a quick grid for all sets followed by each set's full key. Extra sets cost nothing: the model is asked once.

### Demo web page

To show it in a browser instead of a terminal:

```powershell
cargo run -p teacher -- --serve
```

Then open http://localhost:8080. Type a request (or click an example), pick a model and how many sets, and press **Make paper**: you get the questions on the page (tick *Show answers*, switch sets), a PDF preview, and every PDF. It only accepts connections from this PC, and API keys never reach the browser. Papers made there are saved in `output\web\`.

Save a key once with `setx GROQ_API_KEY "PASTE-YOUR-KEY-HERE"` (with your real key), then list the models it can use with `cargo run -p teacher -- --brain groq --list-models`. Local 7B models write poor questions and can be slow without a big GPU; this is an early slice to prove the pipeline.

## Client agents (agentkit)

The engine can now run agents for clients from a folder of config files, so a
new client is a new folder, not new code.

```
my-client/
  project.toml         name + default model
  agents/desk.toml     instructions, tools, helper agents, knowledge on/off
  workflows/*.toml     fixed steps: extract / agent / tool / approval / template
  knowledge/*.md       the business's own info (fees, timings, FAQ...)
  data/                written by the engine: runs/ (one JSON per run), records/ (leads...)
```

```
cargo run -p agentkit -- new my-client                 # copy the starter (a coaching front desk)
cargo run -p agentkit -- check -p my-client            # find mistakes before running
cargo run -p agentkit -- list -p my-client
cargo run -p agentkit -- chat desk -p my-client        # talk to an agent
cargo run -p agentkit -- ask desk "NEET fees?" -p my-client
cargo run -p agentkit -- run enquiry message="NEET ki fees kitni hai? - Riya" -p my-client
cargo run -p agentkit -- runs -p my-client
cargo run -p agentkit -- approve RUN-ID -p my-client   # or --reject --note "why"
```

What a workflow step can be:

| type       | does                                                                  |
|------------|-----------------------------------------------------------------------|
| `extract`  | one model call that must return JSON (`fields = { intent = "one of: a, b" }`) |
| `agent`    | an agent handles a prompt with its tools                              |
| `tool`     | runs a tool directly (irreversible tools need an approval first)      |
| `approval` | pauses the run until someone runs `agentkit approve`                  |
| `template` | plain text, no model                                                  |

Any step can have `when = "{{steps.classify.intent}} == admission"`. Templates
use `{{input.NAME}}` and `{{steps.ID}}` / `{{steps.ID.field}}`. Agents with
`agents = ["counsellor"]` get an `ask_counsellor` tool. Built-in tools:
`search_knowledge` and `save_record`; the CLI adds `system_time`,
`web_search` and `read_webpage`. Agents only get the tools they list.

### Putting a project online (agentkit serve)

```
cargo run -p agentkit -- serve -p my-client                  # chat page + API at http://localhost:8090
cargo run -p agentkit -- serve -p my-client --telegram desk  # ...and a Telegram bot answered by "desk"
```

- The chat page at `/` is for demos: pick an agent and talk to it.
- The API (JSON): `GET /api/project`, `POST /api/agents/{agent}/chat` with
  `{"message": "...", "session_id": "..."}` (leave `session_id` out the first
  time; send back the one you get), `POST /api/workflows/{name}/runs` with
  `{"inputs": {...}}`, `GET /api/runs`, `GET /api/runs/{id}`,
  `POST /api/runs/{id}/approve` with `{"approved": true, "note": "..."}`.
- Telegram: create a bot with @BotFather, then
  `setx TELEGRAM_BOT_TOKEN "PASTE-THE-BOT-TOKEN"` and open a new terminal. Each
  Telegram chat is its own conversation; `/reset` starts over. No public
  address needed (the bot polls Telegram).
- Security: by default only this computer can connect. To listen on the
  network (`--host 0.0.0.0`) you must set `AGENTKIT_TOKEN`; API calls then
  need `Authorization: Bearer <token>`. Each conversation is limited to 20
  messages per 10 minutes and 4,000 characters per message, to protect the
  model bill.

### Coding coach (agentkit template `coding-coach`)

A personal coach on Telegram for interview prep and open source. It coaches;
it never solves problems or opens pull requests for you.

- 08:00 daily: LeetCode's official Daily Challenge (the new problem LeetCode
  posts every day), added to your practice log. Ask the bot for extra
  problems any time; those favour your weak topics. Send your code to the bot for a review; ask for hints
  one step at a time; tell it when you solved it or gave up.
- 18:00 daily: one new beginner-friendly issue on an active open-source
  project in your fields, checked (not assigned, nobody asked for it), with
  a plan to start.
- Sun 20:00: weekly review: solved vs assigned, weak topics, next week's focus.

Start it with **`start-coach.bat`** (keep the window open). The first time it
creates `personal\coding-coach` (git-ignored) and asks for a bot token (make a
separate bot with @BotFather) and your Telegram chat id (send `/id` to the
bot). Edit `personal\coding-coach\knowledge\profile.md` to change your goals,
languages, fields and focus topics. Optional: a read-only `GITHUB_TOKEN` for
more GitHub requests per hour.

Schedules (`schedules/*.toml`) work for any project: `workflow`, `at =
"08:00"`, optional `days = ["mon", "thu"]`. They run while `agentkit serve` is
running; if the PC was off at the time, they run when it starts again the same
day.

## Where things are stored

All in `%APPDATA%\Dopinder` (change it with `storage.data_dir`):

| File | What |
|---|---|
| `dopinder.toml` | your config |
| `notes.json` | your notes |
| `audit.log` | every tool call Dopinder made, one JSON object per line |
| `logs\dopinder.log.<date>` | detailed debug log (set `DOPINDER_LOG=trace` for even more) |

## How it's built

```
dopinder/
├── Cargo.toml                 workspace: shared versions, list of crates
└── crates/
    ├── engine-core/           THE ENGINE (knows nothing about Dopinder)
    │   ├── agent.rs           the loop: ask brain → run tools → repeat
    │   ├── brain.rs           Brain trait: any language model
    │   ├── tool.rs            Tool trait + RiskLevel
    │   ├── registry.rs        the set of tools
    │   ├── safety.rs          confirmations + audit log
    │   ├── event.rs           events for the UI
    │   ├── message.rs         conversation types
    │   ├── structured.rs      ask for JSON in a fixed shape
    │   └── testing.rs         fake brain for tests
    ├── engine-brain/          Brain implementations (ollama.rs, claude.rs, pricing.rs)
    │                          + spec.rs: "gemini:gemini-3.5-flash" -> a brain
    ├── engine-flow/           agents + workflows from config files (client agents)
    ├── engine-docs/           Typst templates + JSON data -> PDF
    ├── engine-tools/          the Phase 1 tools, one file per area
    ├── engine-channels/       HTTP API, demo chat page, Telegram bot (shared chat sessions)
    ├── agentkit/              CLI for client projects (new/check/ask/chat/run/approve/serve)
    ├── dopinder/              THE APP: config file, terminal UI, wiring
    └── teacher/               Product 1: request -> DPP + answer key PDFs
```

One turn, step by step:

```
you > find my resume and open it
  step 1  model → find_files {query: "resume"}        tool → "1. C:\...\Resume.pdf"
  step 2  model → open_file {path: "C:\...\Resume.pdf"}  tool → "Opened"
  step 3  model → "Opened your resume."               ← answer shown to you
```

Before each tool runs, the engine checks its risk level against `safety.confirm_at` and asks you y/n if needed. Every call is written to the audit log.

## Adding a tool

1. Create a struct and implement `engine_core::Tool` for it (copy `crates/engine-tools/src/system.rs` as a starting point):
   - `name`: snake_case, what the model calls
   - `description`: when to use it. Small models depend on this, so be specific.
   - `parameters`: a JSON Schema for the arguments
   - `risk`: `Safe`, `Moderate` or `Dangerous`
   - `run`: do the work and return text for the model
2. Register it in `engine_tools::register_all` (`crates/engine-tools/src/lib.rs`).
3. Add a test next to it, then run `cargo test`.

The agent loop doesn't change.

## Development

```powershell
cargo test             # run all tests (no Ollama needed; tests use a scripted fake brain)
cargo clippy           # lint
cargo run              # debug build, faster to compile
cargo run --release    # optimised build, faster to run
```

## Phase 1 limits

- Reminders only fire while Dopinder is running (Phase 5 makes them persistent).
- `read_file` reads text files only; PDF and Word support comes later.
- Memory is just the current conversation plus notes (long-term memory is Phase 2).
- DuckDuckGo search is free but can be rate-limited. Switch to Brave for reliability.
