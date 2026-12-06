# Working on Kept

## Parallel agents

Run **at most three** delegated agents or sessions at a time. Wait for one to report
before starting the next, unless the user explicitly asks for more. Running more than
that saturates the machine — Rust release builds and Vite builds go from seconds to
minutes, which makes every agent slower and the feedback loop useless.

## Feature tracker

The board lives in **Windshift**, workspace **Kept** (key `KEPT`):
<https://windshift.james-buckley.workers.dev/workspaces/3/board>

Use the `windshift` MCP server (configured in `.vscode/mcp.json`) for all board
reads and writes. Do not edit `docs/features.json` — it is a frozen archive of the
pre-Windshift board and is no longer the source of truth.

Board shape:

- **Statuses** — `Backlog`, `Planned`, `In Progress`, `Blocked`, `Shipped`.
- **Area** — a workspace label (`Capture`, `Interface`, `Settings`, …). Filter or
  group by label to get the old area view.
- **Item type** — `Task` for everything.

Move a card to **In Progress** *before* any code, docs or tests for it are started,
and leave it there while the work is being written, tested and committed. Move it to
**Shipped** only once it is tested and shipped (committed on the release branch).
A card in Backlog or Planned means no work has started on it; do not start work on a
card without moving it first.
