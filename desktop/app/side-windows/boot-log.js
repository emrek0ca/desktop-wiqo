// Loaded before the interface's bundle: any error while it starts (or later) is written to desktop.log through the ui_log command.
(() => {
  const send = (message) => { try { window.__TAURI__?.core?.invoke("ui_log", { message: String(message) }); } catch { /* nothing to report to */ } };
  addEventListener("error", (event) => send(`${event.message} @ ${event.filename}:${event.lineno}:${event.colno} ${event.error?.stack || ""}`));
  addEventListener("unhandledrejection", (event) => send(`unhandled: ${event.reason?.message || ""} ${event.reason?.stack || event.reason}`));
  const original = console.error;
  console.error = (...args) => { send(args.map((a) => (a?.stack || (typeof a === "object" ? JSON.stringify(a) : a))).join(" ")); original.apply(console, args); };
  send(`boot ${location.href}`);
  setTimeout(() => send(`shown: ${(document.body?.innerText || "").replace(/\s+/g, " ").slice(0, 200)}`), 4000);
})();
