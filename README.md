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
| AI agent with the keys to your whole disk | Agents work inside folders you allow, every action logged |
| "How much space do I actually have?" | One honest overview, read from each provider |

## Why people will love it

- **Everything in one drive.** Multiple Google Drive accounts, local disks, NAS, Telegram and other clouds become a single drive letter on Windows, a single mount on Linux and macOS. Every app on your computer can open it like a normal disk.
- **An Explorer you already know.** Grid and list views, photos grouped by day, tiny thumbnails that load as you scroll, previews for image, video, audio, PDF and text, and right-click copy, cut and paste between any two places.
- **Transfers that respect your time.** Parallel streams, server-side copy between Google Drive accounts, MD5 checks that skip files already identical, and speed presets tuned for thousands of small files or one huge video.
- **Backup that forgives mistakes.** Scheduled daily, weekly or monthly, with a real calendar picker. Snapshot mode keeps yesterday's version when today goes wrong, so a deleted or corrupted file is a restore, not a disaster. Restore tests prove your backup actually works.
- **Two copies, two homes.** Replication writes the same backup to two independent locations, different accounts, different providers. One account locked, one disk dead, one provider down: your data is still there.
- **Telegram as a spare vault.** A private Telegram channel becomes an extra storage location for a second or third copy, with large files split automatically. A spare, never your only copy.
- **Know your space.** Total, used and free capacity for every connected store, read directly from each provider. No invented numbers, no "unlimited" promises.
- **Built for AI agents.** Claude Code, Codex and other agents connect over MCP or a local API and manage files inside boundaries you set: allowed folders only, write and delete as separate switches, exact-path confirmation for delete, every action audit-logged. Your agent works. Your data stays yours.

## Quick start

1. Download a release package and unzip it. Keep the app and its engine binary in the same folder.
2. Run the app. Your browser opens the local interface, nothing leaves your machine.
3. Connect your first Google Drive on Google's own sign-in page, add a second store, and watch them become one drive.

Mounting as a drive letter on Windows uses the free WinFsp driver, installed once.

## Safety, by design

- You sign in on each provider's own page. Drivika never sees your password, and you can revoke access at any time.
- Tokens stay on your machine. Nothing is sent to our servers, because there is no our server in your data path.
- Agent access is locked by default. Delete needs exact-path confirmation. Mirror sync needs its own switch.
- Sensitive files such as keys and tokens can be excluded from every transfer and backup.
- We will never promise unlimited storage. Connect a few accounts with a clear purpose, primary, backup, work, and keep important data in two independent places.

## Status

Adam Drivika is in early development, version 0.12.0, and already used daily by its makers. Windows builds are not code-signed yet, so SmartScreen may warn on first install. A dedicated OAuth client, trademark checks and signed releases are on the road to public launch.

## Build from source

Requires Rust. Release packages place the transfer engine binary next to the app executable.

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

Found a bug or want a feature? Please [open an issue](https://github.com/adamwang99/adam-drivika/issues).

## License

MIT. See [LICENSE](LICENSE). Free for personal and business use, including commercial use, keeping the copyright notice. Third-party components keep their own licenses, included in release packages.

---

*Adam Drivika is made by Adam Uses AI. Learn with discernment · Work with purpose.*

> Provider names and logos shown are trademarks of their respective owners. Adam Drivika is not affiliated with or endorsed by Google, Telegram, Discord, Box, Microsoft or Dropbox.
