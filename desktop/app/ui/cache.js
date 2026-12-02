// What the window last saw from the server, kept on this computer (IndexedDB), so a list or a conversation draws at once and the server's answer only
// corrects it. One person's copy never shows to another: every key carries the account, and signing out empties the store.
(() => {
  const STORE = "kv";
  const KEEP = 40; // conversations whose messages are kept; the least recently opened go first
  let account = "";
  let opened = null;

  function db() {
    if (!opened) {
      opened = new Promise((resolve) => {
        try {
          const request = indexedDB.open("wiqo-cache", 1);
          request.onupgradeneeded = () => request.result.createObjectStore(STORE);
          request.onsuccess = () => resolve(request.result);
          request.onerror = () => resolve(null);
        } catch { resolve(null); }
      });
    }
    return opened;
  }

  async function run(mode, work) {
    const base = await db();
    if (!base) return undefined;
    return new Promise((resolve) => {
      try {
        const tx = base.transaction(STORE, mode);
        const result = work(tx.objectStore(STORE));
        tx.oncomplete = () => resolve(result?.result);
        tx.onerror = tx.onabort = () => resolve(undefined);
      } catch { resolve(undefined); }
    });
  }

  const key = (name) => `${account}|${name}`;

  async function get(name) {
    if (!account) return undefined;
    const entry = await run("readonly", (store) => store.get(key(name)));
    return entry?.value;
  }

  async function set(name, value) {
    if (!account) return;
    await run("readwrite", (store) => store.put({ value, at: Date.now() }, key(name)));
    if (name.startsWith("messages:")) prune();
  }

  let pruning = false;
  async function prune() {
    if (pruning) return;
    pruning = true;
    const base = await db();
    if (base) {
      const prefix = key("messages:");
      const found = [];
      await run("readonly", (store) => {
        const cursor = store.openCursor();
        cursor.onsuccess = () => {
          const at = cursor.result;
          if (!at) return;
          if (String(at.key).startsWith(prefix)) found.push([at.key, at.value?.at || 0]);
          at.continue();
        };
        return cursor;
      });
      const old = found.sort((a, b) => b[1] - a[1]).slice(KEEP);
      if (old.length) await run("readwrite", (store) => { for (const [name] of old) store.delete(name); return null; });
    }
    pruning = false;
  }

  async function clear() {
    await run("readwrite", (store) => store.clear());
  }

  window.WiqoCache = {
    get, set, clear,
    /** Whose copy is read and written (the signed-in email); nothing is kept while it is empty. */
    account(email) { account = email || ""; },
  };
  window.addEventListener("wiqo-signed-out", () => { account = ""; clear(); });
})();
