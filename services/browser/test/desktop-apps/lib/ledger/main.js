// Electron: a Ledger window whose File menu holds Export as CSV, PDF and HTML. State goes to $DESKTOP_RUN_DIR/ledger.json.
const { app, BrowserWindow, Menu } = require("electron");
const fs = require("fs");
const path = require("path");

const dir = process.env.DESKTOP_RUN_DIR;
const state = { exports: [] };
const inputs = [];
const flush = () => {
  const file = path.join(dir, "ledger.json");
  fs.writeFileSync(`${file}.tmp`, JSON.stringify({ app: "ledger", pid: process.pid, state, inputs }));
  fs.renameSync(`${file}.tmp`, file);
};
const log = (kind, detail) => {
  inputs.push({ seq: inputs.length + 1, t: Date.now(), kind, detail, window: "Ledger" });
  flush();
};
let config = {};
try {
  config = JSON.parse(fs.readFileSync(path.join(dir, "ledger.config.json"), "utf8"));
} catch {}
flush();

app.whenReady().then(() => {
  const item = (f) => ({
    label: `Export as ${f.toUpperCase()}`,
    click: () => {
      state.exports.push(f);
      log("action", `export ${f}`);
    },
  });
  Menu.setApplicationMenu(Menu.buildFromTemplate([{ label: "File", submenu: ["csv", "pdf", "html"].map(item) }]));
  const win = new BrowserWindow({ width: 640, height: 360, title: "Ledger", webPreferences: { sandbox: true } });
  win.setTitle("Ledger");
  win.on("page-title-updated", (e) => e.preventDefault());
  win.webContents.on("before-input-event", (_e, input) => {
    if (input.type === "keyDown") log("key", input.key);
  });
  win.loadFile(path.join(__dirname, "index.html"), { query: { request: config.request || "" } });
});
app.on("window-all-closed", () => app.quit());
