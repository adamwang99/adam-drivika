# Agent API and MCP

Adam Drivika lets AI agents manage files inside boundaries you set. This
document describes the model as implemented in version 0.15.2, including
where the boundaries stop. The full security model is in
[../SECURITY.md](../SECURITY.md).

## Transports

- **MCP over stdio:** run `adam-drivika mcp` from Claude Code, Codex or any
  MCP client. The desktop UI does not need to be open.
- **Local HTTP:** `POST /agent/tool` with header `X-Agent-Token`. The token
  lives in `agent-token.txt` next to the executable. Never share it, and
  never let an agent read that file: an agent that holds the token can call
  the API as itself, and an agent that can read files outside its granted
  roots is outside the model below.
- **External agents:** set `ADAM_BIND=0.0.0.0` only inside a private network
  such as Tailscale. The management UI stays loopback-only (reachable from
  the local machine only, authenticated by an `HttpOnly` session cookie with
  `Host`/`Origin` validation); external callers can use the Agent API with
  the token and remain bound by policy. Never expose the port to the public
  Internet.

## Policy

`agent-policy.json` next to the executable is re-read on every call.

The app generates a sample for your own computer in Setup, Agent / MCP: your
real Downloads folder and the store names connected on that machine. The
shape is:

```json
{
  "_comment": "Generated for this computer. Change allowed_roots to any folder your agent may touch.",
  "allowed_roots": ["<your Downloads folder>"],
  "allowed_remotes": ["<a store connected on this computer>"],
  "allow_write": true,
  "allow_delete": false,
  "allow_sync": false,
  "max_list_entries": 500
}
```

Defaults are locked: no roots, no remotes, write, delete and sync all off.
An agent may only touch paths inside `allowed_roots` and `allowed_remotes`.
Delete requires confirmation matching the exact path. Mirror sync requires
its own switch plus explicit confirmation.

### What the policy does not cover

- The policy binds an agent only while it works through this API/MCP. **An
  agent that can run arbitrary commands on the computer is outside this
  security model**: it can read the app folder, provider tokens and any
  file your user can read, and bypass the policy entirely. The policy is a
  guardrail for a cooperating agent, not a sandbox for a hostile one.
- Every Agent API call is written to `logs/agent-audit.log` without the
  token. **Actions taken in the management UI are not audit-logged**; the
  audit log covers the Agent API only.
- Inline store options (`store,option=value:`, `:backend:`) are rejected
  for every tool, read or write; use plain `store:path` from the policy.
- The read-only backup vault blocks writes, moves and deletes for agents
  and for manual UI transfer jobs alike. Agents may view and copy files out
  of the vault.
- A backup/snapshot destination cannot be a drive or store root; use a
  named folder inside the store.

## Tools

`ats_status`, `ats_policy`, `ats_list_remotes`, `ats_list_files`,
`ats_stat`, `ats_search`, `ats_size`, `ats_copy`, `ats_snapshot`,
`ats_sync`, `ats_job_status`, `ats_mkdir`, `ats_move`, `ats_delete`.

Copy, snapshot and sync run in the background queue and return immediately;
poll `ats_job_status` for the result. Dry runs never write.

Transfers accept `exclude_secrets`. It is **off by default**: everything is
copied unless the caller opts in. When on, files matching `*.key`, `*.pem`,
`.env`, `*token*`, `*secret*` or `*credential*` are skipped, and the skipped
file names are reported in the job result instead of disappearing silently.
The same option exists on scheduled backup profiles in the UI, where the
profile list shows the last successful run and the last skipped files.

Note on restore tests (UI, Setup → Backup): a restore test does a one-way
comparison from the source to the backup and downloads one sample file from
the backup. It checks those paths; it does not prove every file can be
restored. Agents should report it that way, not as a guarantee.

Telegram and Discord stores are spare copies only: neither provider commits
to storage, their terms may prohibit using them as a storage vault, and
Discord files are not encrypted by Adam Drivika. Agents must not present
them as a sole or guaranteed backup.

## Engine

Transfers run through a separate engine binary next to the app:
[rclone-telegram](https://github.com/ismailbenhallam/rclone-telegram)
v1.76.2 (MIT), an rclone-based build that adds a Telegram backend to [rclone](https://github.com/rclone/rclone) (MIT); upstream describes it as not a fork. The bundled binary reports `rclone v1.76.1-telegram-v1.76.2`.
Agents should use the tools above rather than invoking the engine directly;
direct engine access bypasses the policy and the audit log.

## Reporting security issues

Email [hello@adamusesai.com](mailto:hello@adamusesai.com) privately; see
[../SECURITY.md](../SECURITY.md).
