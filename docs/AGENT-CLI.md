# Operating Gestu Desktop as an agent (`gestu-cli`)

`gestu-cli` lets an agent (or a script) operate a **running** Gestu
Desktop: list projects and jobs, start jobs, check who needs an
answer, answer approvals, and switch screens. It is the same surface
the debug bridge exposes; there is no second, hidden control path.

## Prerequisites

- Gestu Desktop running with `--debug-server` (loopback only).
- The CLI reads the bearer token from `<data_dir>/debug.port`
  (`PORT=` / `TOKEN=` lines; data dir is `$GESTU_HOME` or
  `%LOCALAPPDATA%\Gestu Data`). **Never print, commit, or share the
  token.** It authenticates full control of the running app.

## Commands

```
gestu-cli status
gestu-cli projects
gestu-cli tasks <project_id>
gestu-cli needs-you
gestu-cli dispatch <project_id> <prompt...> [--title T] [--preset safe|standard|full_access]
gestu-cli approve <gate> <id> yes|no
gestu-cli goto <route>
gestu-cli browser navigate <url>
gestu-cli bot hook-url
```

`browser navigate` switches to Projects and navigates the built-in
browser pane (open the pane with the Browser toggle for the page to
be visible; the URL is stored either way). `bot hook-url` prints
this desktop's relay bot-ingress URL — replace
`<BOT_SHARED_SECRET>` with the secret set on the Worker to get the
postable hook (Slack/GitHub/generic; see `MOBILE-PAIRING.md`).

Add `--json` anywhere for the server's raw JSON instead of the
human-readable tables.

Examples:

```
gestu-cli needs-you --json
gestu-cli dispatch abc123 Fix the failing login test --preset standard
gestu-cli approve action 42 yes
```

## Safety rules (binding)

- A dispatch runs under a **preset**: `safe` (look/suggest only),
  `standard` (edits only in the project's safe copy, asks before
  commands/internet/extra spend), `full_access` (only when the user
  understands the risks). Never raise a job's preset above what the
  user asked for.
- `approve` answers a real permission prompt in the app. **Only
  approve when the user explicitly instructed it** for that specific
  request. When unsure, run `needs-you`, summarize, and ask.
- Gates are `action`, `root`, `memory`, `plan`, `soul`. Denying a
  memory request is always safe (dismiss); approving a forget
  request deletes stored memory — treat with care.
- `needs-you` is read-only and safe to poll.

## JSON shapes

- `GET /health` → `{ok, pid, uptimeMs, dataDir, activeRoute}` (bearer-gated like every other route — there is no unauthenticated health exemption)
- `GET /projects` → `{ok, projects:[{id,name,root_path}]}`
- `GET /tasks?project_id=` → `{ok, tasks:[{id,title,status,safety_preset,conversation_id}]}`
- `GET /needs-you` → `{approvals, awaiting_review, pending:[{gate,id,summary}]}`
- `POST /dispatch` `{project_id, prompt, title?, preset?}` → `202 {ok, task_id}`
- `POST /approve` `{gate, id, approve}` → `200 {ok, resolved}`
- `POST /navigate` `{route}` → `200 {ok, activeRoute}`
- `POST /browser/navigate` `{url}` → `200 {ok, url}` (400 on invalid URL)
- `GET /bot/hook-url` → `200 {ok, hook_url}`

Errors are `{ok:false, error:"..."}` with a plain-language message
suitable to relay to the user verbatim.
