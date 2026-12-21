// Extract the inline script from src/ui.html and syntax-check it with
// node --check, so a Rust-ism like .starts_with() cannot ship again.
const fs = require("fs");
const os = require("os");
const path = require("path");
const { execFileSync } = require("child_process");
const html = fs.readFileSync(path.join(__dirname, "..", "src", "ui.html"), "utf8");
const m = html.match(/<script>([\s\S]*)<\/script>/);
if (!m) { console.error("No inline script found in src/ui.html"); process.exit(1); }
const tmp = path.join(os.tmpdir(), "drivika-ui-check.js");
fs.writeFileSync(tmp, m[1]);
execFileSync(process.execPath, ["--check", tmp], { stdio: "inherit" });
console.log("ui.html inline script: syntax OK");
