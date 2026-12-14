# Changelog

## 2026-12-14
- Hosting on Fly.io: Dockerfile, `fly.toml`, a start script running the coach and a public front-desk demo on one machine.
- `--public-chat`: anyone may chat; workflows, runs and approvals stay locked on a public server.
- Usage numbers can be pushed from a server with a GitHub token (passed through git's environment, never shown).
- Agents that serve many people: `per_user = true` gives every person their own data folder (profile, logs); shared agents keep one.
- Schedules can run once per person and send each their own message.
- `agentkit serve --publish-usage <repo>`: pushes user and solved-problem counts (counts only) to the `usage` branch every 6 hours, for the README badges.
- Coding coach opened to other students, with onboarding (name, level, language, fields).
- Coding coach live on Telegram: LeetCode Daily Challenge every morning, one open-source issue a day, weekly review.

## 2026-12-13
- Schedules (`schedules/*.toml`) with same-day catch-up after downtime.
- Telegram: private bots (allowlist), `/id`, bots that message first; scheduled messages join the chat history.
- Read-only LeetCode tools (daily challenge, pick a problem, read a problem) and GitHub tools (find beginner-friendly issues on active projects, read an issue).
- `read_records` tool; agentkit project templates (`front-desk`, `coding-coach`).

## 2026-12-07
- Channels: REST API, demo chat page, Telegram bot; per-conversation sessions with rate and size limits; token-protected API.
- `engine-flow`: agents and workflows from config files, agents as tools, approval steps, runs saved after every step, `search_knowledge` and `save_record` tools.
- `agentkit` CLI and the coaching-institute front-desk starter; first live run with Gemini.

## 2026-11-26
- Fallback chains across models; question papers in shuffled sets A-D.

## 2026-11-25
- Engine core working end to end with local Ollama models.
- Claude provider with prompt caching and cost tracking; structured JSON output with a corrective retry; Gemini, Groq, OpenRouter and Together through one OpenAI-compatible client.
- Typst PDF rendering; Hindi question-paper and answer-key generator.

## 2026-11-23
- First version of the engine: agent loop, `Brain` and `Tool` traits, tool registry, risk levels, confirmations, audit log, events, scripted brain for tests; 17 desktop tools; CLI.
