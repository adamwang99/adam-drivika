# Security

Adam Drivika is a local app. It runs on your computer, talks to storage
providers you connect, and has no server of ours in the data path. This page
describes the security model as implemented in version 0.15.2, including its
limits.

## Accounts and credentials

- Sign-in happens on each provider's own page. Adam Drivika never sees or
  stores your passwords, and you can revoke access at the provider at any
  time.
- Provider access tokens stay on your machine, in the transfer engine's
  configuration next to the app. Nothing is sent to Adam servers, because
  there is no Adam server in your data path.
- Declared account emails are stored only as a masked form plus a hash, used
  to warn when the main store and the backup store are the same account.

## Management interface

- The management UI is served on **loopback only**. It is never served to
  non-local callers, even when the Agent API is bound to a private network
  interface for external agents.
- The UI authenticates with a session cookie marked `HttpOnly`, so page
  scripts cannot read the session secret. The secret is not embedded in the
  page and never appears in URLs (previews, downloads and thumbnails rely on
  the cookie, not on a token in the query string).
- Requests are validated against the expected `Host` and `Origin` headers.
  This is aimed at other web pages in your browser trying to drive the local
  app (cross-site requests and DNS-rebinding style attacks). It does not
  protect against software already running on your computer as your user;
  nothing at this layer can.

## Agent access

- Agent access (MCP over stdio, or the local HTTP Agent API with its own
  token) is **deny by default**: only folders and remotes listed in
  `agent-policy.json` are reachable, and write, delete and mirror sync are
  separate switches, all off by default. Delete requires confirmation
  matching the exact path; mirror sync requires its own switch plus explicit
  confirmation.
- The policy binds an agent only while it works **through the Agent
  API/MCP**. An agent that can also run arbitrary commands on your computer
  (a shell, a code interpreter with filesystem access, and so on) is
  **outside this security model**: it can read the configuration, tokens and
  files directly and bypass every boundary above. Only give that kind of
  access to agents you fully trust, and do not treat the policy as a sandbox
  for them.
- Every Agent API call is written to `logs/agent-audit.log` (without the
  agent token). **Actions taken in the management UI are not audit-logged**;
  the audit log covers the Agent API only, so it is not a complete record of
  everything the app did.

## Backup and vault safeguards

- A backup destination cannot be a drive or store root; it must be a named
  folder inside the store. This keeps snapshot `current`/`versions` layout
  and any pruning away from the root of a store.
- The read-only backup vault blocks writes, moves and deletes inside it.
- Agents may only use plain `store:path` names from the policy. Inline
  store options such as `store,option=value:` are rejected for every
  agent tool, read or write, so a permitted store cannot be redirected.
  That block applies to agent calls **and to manual transfer jobs** started
  from the UI. Scheduled backups still write to the backup store itself as
  configured; only the vault view is read-only. Viewing and copying files
  out of the vault remain allowed.
- Excluding sensitive files is optional and **off by default**, so backups
  and transfers are complete unless you opt in. When enabled for a transfer
  or backup profile, files matching `*.key`, `*.pem`, `.env`, `*token*`,
  `*secret*` or `*credential*` are skipped, and the skipped file names are
  reported (for backup profiles, in the profile list as the last skipped
  files) instead of disappearing silently. Only enable it if those files
  are backed up somewhere else.
- A restore test does a **one-way comparison** from the source to the
  backup and downloads **one sample file** from the backup. That checks
  those paths and surfaces many real problems, but it does not prove that
  every file can be restored, and extra or stale files that exist only in
  the backup are outside what the one-way check reports.

## Telegram and Discord spare copies

- Files stored through Discord are **not encrypted** by Adam Drivika. Anyone
  who obtains the channel webhook can post and delete messages in that
  channel, so treat the webhook as a write key: private channel only, never
  share it. Only send non-sensitive data, or files you have already
  encrypted yourself.
- Neither Telegram nor Discord commits to storing your files. Limits can
  change, content can be removed, accounts can be restricted, and each
  provider's terms may prohibit using the service as a general-purpose
  storage vault. Check the current terms before relying on either. Use them
  as a second or third copy only, never your only copy, and replicate
  important data to two independent locations.

## Transfer engine

Transfers are performed by a separate engine binary placed next to the app:
[rclone-telegram](https://github.com/ismailbenhallam/rclone-telegram)
v1.76.2 (MIT), an rclone-based build that adds a Telegram backend to [rclone](https://github.com/rclone/rclone) (MIT); upstream describes it as not a fork. The bundled binary reports `rclone v1.76.1-telegram-v1.76.2`.
It runs with your user's permissions and holds the provider configuration,
so treat the app folder as sensitive: anyone who can read it can use your
connected stores.

## Releases

There is no release package on GitHub Releases yet; build from source for
now. When release packages are published, each will include a checksum so
you can verify the download. Until builds are code-signed, Windows
SmartScreen may warn on first run.

## Reporting a vulnerability

Please report security issues privately by email to
[hello@adamusesai.com](mailto:hello@adamusesai.com) before public
disclosure. Include the version, your operating system, and steps to
reproduce. Please do not open a public issue for an unpatched vulnerability.
