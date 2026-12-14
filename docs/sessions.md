# Sessions

`mena sessions` (alias `mena ss`) catalogs provider-owned sessions without
copying them into a mena database.

## Command line

```sh
mena ss
mena ss --provider codex
mena ss --provider cursor --limit 20
mena ss --include-empty
mena ss --include-subagents
mena ss --json
mena ss --list
mena ss rename codex:019f... "Refactor session catalog"
mena ss search "refactor" --limit 20
mena ss inspect codex:019f... --all
mena ss resume codex:019f...
mena ss export codex:019f... --out session.md
mena ss trash list
mena ss trash restore codex:019f...
mena ss --since-days 7
mena ss --include-archived
mena ss restore codex:019f...
mena ss relocate /old/project /new/project
mena ss relocate /old/project /new/project --yes "<token>"
```

To speed up large local catalogs without copying transcripts out of provider
stores, `mena` maintains a bounded binary metadata and directory-mtime cache at
`$XDG_CACHE_HOME/mena/sessions-v3.bin` (or the platform cache directory).
Unchanged provider subtrees skip re-parsing and `mena ss search` scans transcript
files concurrently across worker threads.

`--provider` accepts `claude`, `codex`, `cursor`, `gemini`, `goose`, `grok`,
`opencode`, `pi`, `omp`, or `agy`; `goose` has no native local session catalog and
always lists nothing. `--limit` must be at least 1. Cursor, Grok, and Antigravity (`agy`) draft
sessions without messages/steps are hidden unless `--include-empty` is present.
Archived Cursor sessions are hidden unless `--include-archived` is present.
`--since-days N` keeps sessions updated within the last N days of 86400 seconds.
SubAgent sessions identified by native metadata are hidden by default in the
browser, plain table, and JSON. `--include-subagents` includes them; the browser
also supports `a` to toggle visibility. Filters apply before `--limit`, so hidden
SubAgents do not consume the limit.

Identification uses Codex `session_meta.payload.source.subagent`, OpenCode
`parentID`, Cursor `isSubagent` (native column or JSON header), and Antigravity
`parent_conversation_id` / `nesting_depth`. The list marks
these rows with `[SubAgent]` in a dedicated `Type` column (`-` for other rows);
the plain table prefixes the title instead. Details show the parent session ID when recorded.
Codex forks alone do not imply a SubAgent. Titles and timestamps are never used
to guess the type. Providers without a recognized marker retain their rows.
Claude's nested `subagents/` transcripts share the parent's session ID and
cannot be resumed independently, so they remain excluded even with this flag.

A saved-session target is `provider:session-id`. An unqualified ID or prefix is
accepted only when it resolves to one logical session.

`mena ss rename` sets a mena-owned display title. Native session files are not
modified. A whitespace-only title removes the overlay and restores the
provider-native title. Overlay entries live in
`~/.config/mena/session-titles.toml` (or `$XDG_CONFIG_HOME/mena/session-titles.toml`
when that variable is set). Deleting a session also removes its overlay entry.

## Interactive browser

The browser reads detail lazily, so opening a large catalog does not parse every
transcript up front. `--list` prints the plain table without opening the full-
screen browser. Search, selection, grouping, expanded directories, pane focus,
and SubAgent visibility survive `1`–`4` navigation for the current run. Pressing
the current surface's number keeps its state. Nothing is persisted to disk.

| Key | Action |
|---|---|
| `↑` / `↓`, `j` / `k` | Move through visible rows |
| `PgUp` / `PgDn`, `Home` / `End` | Move by page or jump to an edge |
| `/` | Filter target, provider, project, and title; Enter closes the box |
| `m` | Search transcripts: Enter starts a cancellable scan that stops at the first hit and shows that snippet on a second line |
| `g` | Toggle flat or project-grouped rows |
| `a` | Show or hide identified SubAgent sessions |
| `Space` | Toggle a delete mark on the selected row |
| `Enter` / `i` | Open the selected session (or expand a group header) |
| `t` | Rename the selected session (Enter saves, Esc cancels) |
| `y` | Copy the native resume command to the clipboard |
| `r` | Resume with the provider's native CLI |
| `R` | Hand off to another installed agent |
| `d`, then lowercase `y` | Move the selected session, or every marked session, to the mena trash |
| `f` | Cycle the age filter: all, 1 day, 7 days, 30 days |
| `?` | Show the full keymap overlay |
| `2` / `3` / `4` | Jump to Skills / MCP / Memories |
| `q` / `Esc` | Quit (`Esc` first clears marks when any exist) |

Marks do not lock the browser: every action keeps working on the selected row,
and `d` simply deletes the marked set instead of the selection. The header
shows the committed state as persistent badges — the age filter, project
grouping, and the mark count once marks exist — so a status message can scroll
away without hiding the current filter. Deleting a session attached to a
running agent is still refused, and protected sessions are skipped from a
batch with a notice instead of blocking the whole deletion.

The bottom row keeps `[a] SubAgents on/off` visible alongside the action footer,
including while a status message is displayed. The `Type` column remains visible
in narrow terminals so SubAgent identity does not depend on the title fitting.

The list shows compact targets (`provider:first-8-id-characters`) to leave
room for titles; the detail view, delete confirmations, exports, clipboard
content, and `--json` output always carry the full `provider:session-id`. A
transcript-search hit renders as a muted second line under the title instead of
rewriting it. Full-text search advances in 64 KiB blocks, so Esc can cancel
between blocks. A file exceeding 64 MiB is counted as a load failure, and the
scan continues. Field filters accept the full `provider:session-id` target and
match every whitespace-separated query term. In project-grouped rows, each group header spans the row width
and shows the full project path.

Inside the detail view:

| Key | Action |
|---|---|
| `↑` / `↓`, `j` / `k` | Scroll without moving the outer selection |
| `PgUp` / `PgDn`, `Home` / `End` | Page or jump within the transcript |
| `Shift+↑` / `Shift+↓` | Jump between user and assistant messages |
| `Tab` / `Shift+Tab` | Select and highlight the next / previous visible message |
| `f` / `F` | Fork from the selection / force a context fork; lowercase `y` confirms |
| `s` / `S` | Show conversation-only / complete transcript |
| `/` | Search the transcript; `Enter` keeps, `Esc` cancels |
| `n` / `N` | Jump to the next / previous match after a search |
| `c` / `x` | Copy / export Markdown using the active preview scope |
| `t` | Rename this session and return to the list |
| `y` | Copy the native resume command to the clipboard |
| `r` | Resume this session |
| `R` | Hand off to another installed agent |
| `Esc` / `q` | Return to the list |

Conversation-only exports end in `-conv.md`; complete exports end in
`-full.md`. Metadata and per-model usage remain present in both scopes.

## Fork from a message

Select a visible message with `Tab` / `Shift+Tab`; the entire selected message
has a contrasting blue background, bright text, and a blue border marker.
`f` opens a confirmation naming the boundary and method.
Lowercase `y` creates the fork; `Esc` cancels. `F` forces a context fork.
Message selection is separate from scrolling and does not modify the transcript.

- **Native fork:** available at a completed Codex assistant turn boundary. mena
  calls [Codex `thread/fork`](https://learn.chatgpt.com/docs/app-server) with
  `lastTurnId`, retaining that completed turn and its native metadata while
  excluding later turns, then opens the new ID with `codex resume`. The installed
  protocol schema must explicitly support `lastTurnId`; older versions fail
  closed and offer `Shift+F`. The request is bounded to 15 seconds and does not
  ask Codex to generate a turn. Native attachments follow Codex's own fork semantics.
- **Context fork:** available from any loaded message. mena hands off only the
  history prefix through that message, including preceding tool/system records,
  to a fresh Claude, Codex, or OMP chat. It prefers the original provider when
  that provider is one of those targets and installed; otherwise a target picker
  opens. It does not use OMP's whole-session importer. Full-session token/cost
  totals are omitted from the prefix. This transfers context rather than native
  conversation structure.

Both methods create an independent conversation and leave the source transcript
unchanged. They do not rewind workspace files or revive historical tool/process
state. Context handoff files are private and removed when the target exits.
Codex forks keep their own first `session_meta` identity, even when they contain
inherited parent metadata; they appear as separate rows and delete independently.
The detail view shows their native parent session ID when present.

## Continue with another agent

Uppercase `R` keeps lowercase `r` native and opens a target selector. Only
installed targets with a supported route are shown.

| Source session | Target | Transfer |
|---|---|---|
| Claude Code | Oh My Pi | Native `omp --from-claude` importer |
| Codex | Oh My Pi | Native `omp --from-codex` importer |
| Any other cross-agent route to Claude, Codex, or OMP | Selected target | Handoff into a fresh session |

OMP's import flags open OMP's own source picker because its CLI does not accept
the already-selected foreign session ID or path. mena displays the source
target to select. OMP creates its own new session; mena never passes a Claude or
Codex ID to `omp --resume`.

A handoff loads the complete bounded transcript, writes a temporary Markdown
file inside the recorded project with private `0600` permissions on Unix, and
starts the target with a prompt pointing to that file. The file is removed when
the target process exits. The target receives persisted context, not live
runtime state: tool results, processes, permissions, hooks, and uncommitted
workspace state must be verified again. The source session remains unchanged.

## Persisted metrics

Depending on the provider record, detail can show duration, time to first token,
token breakdown, cost, finish reason, retry count, and structured errors.
Tool calls can show their native status, duration, exit code, and error.

Missing fields are omitted. In particular, mena does not estimate token cost
from public prices and does not assign a per-call Tool token value when the
provider did not persist one.

## JSON output

`mena ss --json` emits the catalog shape used by automation:

```json
{
  "target": "codex:019f...",
  "agent": "codex",
  "session_id": "019f...",
  "is_subagent": false,
  "parent_session_id": null,
  "title": "Refactor session catalog",
  "project": "/work/mena",
  "log": "/home/me/.codex/sessions/...jsonl",
  "started_at": "2026-08-12T08:00:00Z",
  "updated_at_unix": 1786500000
}
```

`title` is the displayed title: a mena overlay when one exists, otherwise the
provider-native title or first-message preview. The command does not claim
fields that are absent from the catalog record.
`is_subagent` reports whether native metadata identifies a SubAgent;
`parent_session_id` is its native SubAgent or fork parent ID when available, otherwise `null`.

## Safety and live-session association

Resume commands are constructed as a program plus argv and never passed to a
shell. The selected project must still exist before mena starts the provider.
Cross-agent launch commands follow the same shell-free rule. Handoff files are
private, non-persistent, and never written into a provider's session store.

An active indicator requires exact provider-native evidence:

- Claude Code runtime metadata must agree on PID, process start, project, and
  session identity.
- Grok reads `$GROK_HOME/active_sessions.json` (default `~/.grok`) and requires
  a matching PID; when that file records a cwd, it must match the live process.
  If that file is missing or stale, Grok falls back to the process holding
  exactly one cataloged session directory open (`/proc` on Linux or `lsof` on
  macOS). The transcript `updates.jsonl` is often not among the open files.
- Pi and Oh My Pi require the live process to hold exactly one cataloged native
  transcript open (`/proc` on Linux or `lsof` on macOS).
- A resume argument is launch evidence only because an agent may switch
  sessions without restarting.

Project equality, recency, and timestamps alone never establish an exact
association. If evidence is missing or ambiguous, no session is marked active,
but deletion still fails closed for that provider's catalog.
SubAgent visibility is a display filter; hidden sessions remain in the safety
catalog for live-session association and deletion protection.

Deletion moves native files into `trash/sessions` under the mena config
directory and writes a `session.json` manifest. `mena ss restore` puts one
entry back and refuses to overwrite a path that already exists. Cursor index
rows are copied into that manifest before they are removed. New manifests preserve
all native row columns and SQLite value types, including `isSubagent`. Restoring
refuses a conflicting row and retains the trash entry; it never silently ignores
or overwrites a conflict. Older manifests retain only the fields they recorded.

`mena ss relocate` moves a Claude Code project store after its directory was
renamed. A preview prints a confirmation token. Committing copies the store
aside, renames it, and rewrites only top-level `cwd` and `projectPath` fields.
It refuses symlinks, a destination that already exists, files written in the
last minute, and paths that encode to the same Claude directory.

Deletion also rejects:

- a session absent from the current catalog;
- unsafe IDs or path traversal;
- canonical paths or nested symlinks escaping provider-owned roots;
- a session protected by a running agent. Batch deletion skips protected
  sessions and reports them instead of aborting the batch; a protected
  session is never deleted.

Exports are created atomically, never overwrite an existing file, and use mode
`0600` on Unix.

## Grok sessions

Grok stores one directory per session under `$GROK_HOME/sessions`, grouped by a
percent-encoded working directory (default `$GROK_HOME` is `~/.grok`). When the
encoded name exceeds 255 bytes, Grok uses a slug plus hash and writes the
original path to `.cwd` inside the group.

```text
$GROK_HOME/sessions/<percent-encoded-cwd>/<session-id>/
  summary.json
  updates.jsonl
```

`mena` catalogs a session when `updates.jsonl` exists. Draft directories that
only have `summary.json` stay hidden unless `--include-empty` is present. The
project path
comes from `summary.json` `info.cwd`, then `.cwd`, then a percent-decoded group
name — never the encoded directory name itself. Group-level
`prompt_history.jsonl`, the root `session_search.sqlite` index, and nested
`subagents/` metadata directories are not catalog rows. Child sessions that
Grok stores as ordinary UUID directories appear as their own rows.

Resume uses `grok --resume <session-id>` with the catalog UUID, never a title
and never `-c` / `-s`. Deletion removes that session directory tree only. It
does not rewrite `session_search.sqlite` and does not touch `$GROK_HOME/worktrees`
or `worktrees.db`. Grok's own `grok sessions search` may stay stale until Grok
rebuilds that index.

Token counts are taken from persisted `turn_completed.usage` fields when
present. `costUsdTicks` is not converted into dollars.

## Antigravity (`agy`) sessions

Antigravity CLI stores conversation summaries in
`~/.gemini/antigravity-cli/conversation_summaries.db` and per-conversation state
across:

```text
~/.gemini/antigravity-cli/
  conversation_summaries.db
  conversations/<session-id>.db
  presence/<session-id>.lock
  brain/<session-id>/.system_generated/logs/{transcript.jsonl,transcript_full.jsonl}
```

`mena` filters to CLI conversations (`app_data_dir = 'antigravity-cli'`), hides
`step_count = 0` drafts unless `--include-empty` is present, and identifies
SubAgents via `parent_conversation_id` / `nesting_depth > 0`. Detail loading
prefers `transcript_full.jsonl` when within bounded read limits, strips the
`<USER_REQUEST>` prompt envelope, and aggregates persisted `PLANNER_RESPONSE`
token counts (`input_tokens`, `cache_read_tokens`, `output_tokens`). Live
association checks open `presence/<id>.lock`, `brain/<id>/...`, and
`conversations/<id>.db` file descriptors as well as `--conversation` /
`--resume` / `-r` argv; unconfirmed `agy` processes fail closed for deletion.
Resume invokes `agy --conversation <session-id>`, and deletion moves
`brain/<id>/`, `conversations/<id>.db*`, `presence/<id>.lock`, and snapshotted
rows from `conversation_summaries` / `conversation_parents` into the mena trash
so `mena ss restore` can put them back.
