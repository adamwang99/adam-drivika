![Adam Drivika](assets/banner.webp)

# Adam Drivika

### One drive for all your storage.

![License: MIT](https://img.shields.io/badge/license-MIT-amber.svg)
![Free](https://img.shields.io/badge/price-free-brightgreen.svg)
![Windows](https://img.shields.io/badge/Windows-supported-blue.svg)
![Linux](https://img.shields.io/badge/Linux-supported-blue.svg)
![AI agents](https://img.shields.io/badge/AI%20agents-MCP%20ready-purple.svg)

**Your files live everywhere. Now they live in one drive.**

A Google Drive for work. Another for family photos. A hard disk full of video. A NAS in the corner. A Telegram account you could use as a spare vault. Every provider wants you inside its own app, its own tab, its own limits.

**Adam Drivika brings them home.** Connect the storage you already own and see it as one virtual drive on your computer, one Explorer-style window, one place to copy, back up, replicate and let your AI agents work, safely.

Free and open source. Your accounts, your data, your machine. We never host your files and never see your passwords.

## The 60-second pitch

| The old way | With Adam Drivika |
|---|---|
| Five apps, five tabs, five logins | One drive letter, one window |
| Download from Drive A, upload to Drive B | Server-side copy, your network untouched |
| Backup overwrites yesterday's good file | Snapshots keep every version you may need |
| One account locked, everything gone | Two copies, two independent homes |
| AI agent with the keys to your whole disk | Agents work inside folders you allow, agent actions audit-logged |
| "How much space do I actually have?" | One honest overview, read from each provider |

## Why people will love it

- **Everything in one drive.** Multiple Google Drive accounts, local disks, NAS, Telegram and other clouds become a single drive letter on Windows, a single mount on Linux and macOS. Every app on your computer can open it like a normal disk.
- **An Explorer you already know.** Grid and list views, photos grouped by day, tiny thumbnails that load as you scroll, previews for image, video, audio, PDF and text, and right-click copy, cut and paste between any two places.
- **Transfers that respect your time.** Parallel streams, server-side copy between Google Drive accounts, MD5 checks that skip files already identical, and speed presets tuned for thousands of small files or one huge video.
- **Backup that forgives mistakes.** Scheduled daily, weekly or monthly, with a real calendar picker. Snapshot mode keeps yesterday's version when today goes wrong, so a deleted or corrupted file is a restore, not a disaster. A restore test does a one-way comparison from the source to the backup and downloads one sample file from the backup, so problems surface early. It checks those paths; it does not prove every file can be restored.
- **Two copies, two homes.** Replication writes the same backup to two independent locations, different accounts, different providers. One account locked, one disk dead, one provider down: your data is still there.
- **Telegram and Discord as spare copies.** A private Telegram channel or a private Discord channel becomes an extra storage location for a second or third copy, with large files split automatically. Neither provider commits to storing your files, and their terms may not allow using them as a general-purpose storage vault, so check the terms and never keep your only copy there. Discord files are **not encrypted** by Adam Drivika: only send non-sensitive data, or files you have already encrypted yourself.
- **Know your space.** Total, used and free capacity for every connected store, read directly from each provider. No invented numbers, no "unlimited" promises.
- **Built for AI agents.** Claude Code, Codex and other agents connect over MCP or a local API and manage files inside boundaries you set: allowed folders only, write and delete as separate switches, exact-path confirmation for delete, and every Agent API action audit-logged (actions you take yourself in the interface are not audit-logged). This boundary applies to agents that work through the Agent API/MCP. An agent that can also run arbitrary commands on your computer is outside this security model: it can bypass these boundaries, so only grant that kind of access to agents you fully trust. Your agent works. Your data stays yours.

## Quick start

There is **no release package on GitHub Releases yet**. For now, build from source (see [Build from source](#build-from-source) below) and keep the transfer engine binary in the same folder as the app. When release packages are published, each one will come with a checksum so you can verify the download before running it.

1. Build the app from source and place the engine binary next to it.
2. Run the app. Your browser opens the local interface; the interface is served on loopback only, so it is reachable from this computer, not from your network.
3. Connect your first Google Drive on Google's own sign-in page, add a second store, and watch them become one drive.

Mounting as a drive letter on Windows uses the free WinFsp driver, installed once.

## Safety, by design

- You sign in on each provider's own page. Drivika never sees your password, and you can revoke access at any time.
- Provider tokens stay on your machine. Nothing is sent to our servers, because there is no our server in your data path.
- The management interface is served on loopback only. It authenticates with an `HttpOnly` session cookie (the session secret is not embedded in the page or in URLs), and requests are checked against the expected `Host` and `Origin` to block cross-site and DNS-rebinding style attacks from other pages in your browser.
- Agent access is locked by default and limited to the folders and remotes you grant in the policy. Delete needs exact-path confirmation. Mirror sync needs its own switch. Every Agent API action is written to the audit log; actions you take yourself in the interface are not audit-logged. An agent that can run arbitrary commands on your computer is outside this model and can bypass these boundaries.
- A backup destination cannot be a drive or store root; pick a named folder inside the store. The read-only backup vault blocks writes, moves and deletes inside it, including from manual transfer jobs, not just from agents. Scheduled backups still write to the backup store itself as configured; only the vault view is read-only.
- Excluding sensitive files is optional and **off by default**, so a backup is complete unless you choose otherwise. When you turn it on for a transfer or a backup profile, files matching `*.key`, `*.pem`, `.env`, `*token*`, `*secret*` or `*credential*` are skipped, and the skipped file names are reported (for backup profiles, in the profile list) so nothing disappears silently. Only enable it if those files are backed up somewhere else.
- Telegram and Discord make no storage commitment and may change limits or remove content; their terms may also prohibit using them as a storage vault. Discord files are not encrypted by Adam Drivika. Treat both as a second or third copy only, never your only copy.
- We will never promise unlimited storage. Connect a few accounts with a clear purpose, primary, backup, work, and keep important data in two independent places.

Full model: [SECURITY.md](SECURITY.md).

## Status

Adam Drivika is in early development, version 0.15.2, and already used daily by its makers. There is no downloadable release package yet; build from source for now. When packages are published they will include checksums, and until builds are code-signed, Windows SmartScreen may warn on first install. A dedicated OAuth client, trademark checks and signed releases are on the road to public launch.

## Build from source

Requires Rust. The transfer engine binary must sit next to the app executable; building the app alone does not bundle the engine. Future release packages will place both in the same folder and include a checksum.

```bash
cargo build --release
cargo test --release
```

Run the MCP server for agents:

```bash
adam-drivika mcp
```

Agent policy and tools: [docs/AGENT-API.md](docs/AGENT-API.md). Security model: [SECURITY.md](SECURITY.md).

## Contact

Built by Adam Wang (Adam Uses AI).

- Website: [adamusesai.com](https://adamusesai.com)
- YouTube: [@adamdungai](https://www.youtube.com/@adamdungai)
- GitHub: [adamwang99](https://github.com/adamwang99)
- Email: [hello@adamusesai.com](mailto:hello@adamusesai.com)

Found a bug or want a feature? Please [open an issue](https://github.com/adamwang99/adam-drivika/issues). For security issues, email [hello@adamusesai.com](mailto:hello@adamusesai.com) privately instead of opening a public issue (see [SECURITY.md](SECURITY.md)).

## License

MIT. See [LICENSE](LICENSE). Free for personal and business use, including commercial use, keeping the copyright notice. Third-party components keep their own licenses.

The transfer engine is [rclone-telegram](https://github.com/ismailbenhallam/rclone-telegram) v1.76.2 (MIT), an rclone-based build that adds a Telegram backend to [rclone](https://github.com/rclone/rclone) (MIT); upstream describes it as not a fork. The bundled binary reports `rclone v1.76.1-telegram-v1.76.2`. Adam Drivika runs it as a separate binary next to the app; it is not part of this repository's source code.

---

*Adam Drivika is made by Adam Uses AI. Learn with discernment · Work with purpose.*

> Provider names and logos shown are trademarks of their respective owners. Adam Drivika is not affiliated with or endorsed by Google, Telegram, Discord, Box, Microsoft or Dropbox.
