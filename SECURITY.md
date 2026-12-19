# Security

- Sign-in happens on each provider's own page. Adam Drivika never sees or stores your passwords.
- Access tokens stay on your machine. Nothing is sent to Adam servers.
- The management UI binds to localhost by default and is never served to non-local callers, even when the Agent API is exposed on a private network.
- Agent access is deny-by-default: allowlisted folders and remotes, separate write, delete and sync switches, exact-path delete confirmation, and an audit log.
- Backup destinations cannot be a drive root. Mirror sync warns before deleting extra files at the destination.
- Sensitive files (keys, tokens, `.env`, credentials) can be excluded from transfers and backups.
- Replication to two independent locations is recommended for important data. No single provider, including Telegram-style storage, should hold the only copy.
- Report security issues privately to the maintainers before public disclosure.
