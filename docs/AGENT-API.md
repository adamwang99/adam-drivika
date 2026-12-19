# Agent API and MCP

Adam Drivika lets AI agents manage files inside boundaries you set.

## Transports

- **MCP over stdio:** run `adam-drivika mcp` from Claude Code, Codex or any MCP client. The desktop UI does not need to be open.
- **Local HTTP:** `POST /agent/tool` with header `X-Agent-Token`. The token lives in `agent-token.txt` next to the executable. Never share it.
- **External agents:** set `ADAM_BIND=0.0.0.0` only inside a private network such as Tailscale. The management UI stays reachable from the local machine only; external callers can use the Agent API with the token and remain bound by policy. Never expose the port to the public Internet.

## Policy

`agent-policy.json` next to the executable is re-read on every call:

The app generates a sample for your own computer in Setup, Agent / MCP: your real Downloads folder and the store names connected on that machine. The shape is:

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

Defaults are locked: no roots, no remotes, write, delete and sync all off. Delete requires confirmation matching the exact path. Mirror sync requires its own switch plus explicit confirmation. Every agent call is written to `logs/agent-audit.log` without the token.

## Tools

`ats_status`, `ats_policy`, `ats_list_remotes`, `ats_list_files`, `ats_stat`, `ats_search`, `ats_size`, `ats_copy`, `ats_snapshot`, `ats_sync`, `ats_job_status`, `ats_mkdir`, `ats_move`, `ats_delete`.

Copy, snapshot and sync run in the background queue and return immediately; poll `ats_job_status` for the result. Dry runs never write.
