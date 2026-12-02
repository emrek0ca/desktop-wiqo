// The chat: conversations on the left, the reply streaming in the middle (text first, then its cards), this computer's steps and files on the
// right. PC steps run here; the corner panel asks before anything that changes, deletes or sends.
(() => {
  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;
  const R = window.WiqoRender;
  const $ = (id) => document.getElementById(id);
  const uuid = () => crypto.randomUUID();

  let conversation = uuid();
  let conversations = [];
  let messages = [];
  // The members of an open group chat (agent-group-<id>) by id: their names head their replies.
  let members = new Map();
  let turn = null;
  let task = null;
  let remoteTask = null;
  let latestSync = null;
  let syncAccount = null;
  let accountGeneration = 0;
  let remoteAgent = null;
  let syncHistoryKey = "";
  let pending = [];
  /** The code of the Mission whose words are in the composer (Keşfet), until it is sent or the box is emptied. */
  let composedMission = null;
  let interruptedTask = null;
  let renderQueued = false;

  const toast = (message, tone) => {
    const box = $("toast");
    box.textContent = message;
    box.className = `toast ${tone || ""}`;
    box.hidden = false;
    clearTimeout(toast.timer);
    toast.timer = setTimeout(() => (box.hidden = true), 3200);
  };

  // ----- conversation list -----

  function group(date) {
    const day = new Date(date);
    if (isNaN(day)) return "Daha eski";
    const today = new Date();
    today.setHours(0, 0, 0, 0);
    const diff = (today - new Date(day.getFullYear(), day.getMonth(), day.getDate())) / 86_400_000;
    if (diff <= 0) return "Bugün";
    if (diff <= 1) return "Dün";
    if (diff <= 7) return "Bu hafta";
    if (diff <= 30) return "Bu ay";
    return "Daha eski";
  }

  let listSignature = "";

  function renderList() {
    const box = $("conversation-list");
    const query = $("search").value.trim().toLocaleLowerCase("tr");
    // The list is only redrawn when it changed (it used to flash after every answer).
    const signature = JSON.stringify([conversations.map((item) => [item.id, item.title, item.updatedAt, item.preview]), conversation, query]);
    if (signature === listSignature) return;
    listSignature = signature;
    box.replaceChildren();
    const items = conversations.filter((item) => !query || `${item.title || ""} ${item.preview || ""}`.toLocaleLowerCase("tr").includes(query));
    let last = null;
    for (const item of items) {
      const label = group(item.updatedAt);
      if (label !== last) {
        box.append(R.el("div", "conv-group", label));
        last = label;
      }
      const row = R.el("button", `conv${item.id === conversation && document.body.dataset.section === "chat" ? " on" : ""}`);
      row.type = "button";
      row.title = item.preview || "";
      row.append(R.el("span", "conv-title", item.title || item.preview || "Sohbet"));
      row.onclick = () => open(item.id);
      box.append(row);
    }
    if (!items.length) box.append(R.el("div", "conv-empty", query ? "Eşleşen sohbet yok." : "Sohbetlerin burada görünür."));
  }

  async function loadConversations() {
    const owner = syncAccount;
    // The copy on this computer draws the list at once; the server's answer replaces it.
    if (!conversations.length) {
      const kept = await window.WiqoCache.get("conversations");
      if (kept && owner === syncAccount && !conversations.length) { conversations = kept; renderList(); setTitle(); }
    }
    try {
      const value = await invoke("chat_conversations");
      if (owner !== syncAccount) return;
      conversations = value.conversations || [];
      window.WiqoCache.set("conversations", conversations);
    } catch {
      if (owner !== syncAccount) return;
      // Offline: the kept list stays rather than an empty sidebar.
    }
    renderList();
    setTitle();
    renderHome();
  }

  function setTitle() {
    if (document.body.dataset.section !== "chat") return;
    const current = conversations.find((item) => item.id === conversation);
    $("top-title").textContent = current?.title || (messages.length ? messages[0].text.slice(0, 60) : "Yeni sohbet");
  }

  const isGroup = () => conversation.startsWith("agent-group-");

  // A running answer does not hold the window: leaving it for another chat only stops this window from drawing it. The work goes on (the server and this computer
  // run it); its late events carry the old turn and are ignored, and opening that chat again reads what it has so far from the server.
  function leave() {
    turn = null;
    task = null;
    remoteTask = null;
    remoteAgent = null;
    groupLive = new Map();
  }

  async function open(id, refresh = false) {
    if (turn && refresh) return;
    if (!refresh) leave();
    const owner = syncAccount;
    if (!refresh) {
      conversation = id;
      messages = [];
      shownLimit = PAGE;
      remoteTask = null;
      remoteAgent = null;
      window.showSection("chat");
    }
    render();
    renderList();
    members = new Map();
    if (isGroup()) {
      try {
        const opened = await invoke("thread_open", { thread: id });
        members = new Map((opened.thread?.members || []).map((member) => [member.id, member.name]));
      } catch { /* the names are missing; the replies still show */ }
    }
    if (!refresh) {
      const kept = await window.WiqoCache.get(`messages:${id}`);
      if (kept && conversation === id && owner === syncAccount && !messages.length) {
        adopt(kept);
        render(true);
        setTitle();
      }
    }
    try {
      const value = await invoke("chat_messages", { conversation: id });
      if (conversation !== id || owner !== syncAccount || (refresh && turn)) return;
      adopt(value);
      window.WiqoCache.set(`messages:${id}`, { messages: value.messages || [] });
    } catch (error) {
      toast(String(error), "bad");
    }
    render(true);
    setTitle();
    if (latestSync) applyRunSync(latestSync, false);
  }

  /** The server's messages of the open conversation (or the copy kept of them), merged with what this window already shows. */
  function adopt(value) {
    {
      const transient = messages.filter(message => !message.serverId);
      messages = (value.messages || []).map((item) => {
        const role = item.role === "user" ? "user" : "assistant";
        const previous = messages.find(message => item.id && message.serverId === item.id)
          || transient.find(message => item.taskId && message.taskId === item.taskId && message.role === role);
        const text = role === "assistant" && item.agentId && members.has(item.agentId)
          ? `**${members.get(item.agentId)}**\n\n${item.content || ""}` : item.content || "";
        return {
          steps: [],
          confirmations: [],
          ...previous,
          role,
          serverId: item.id,
          taskId: item.taskId,
          text: previous?.syncActive ? previous.text : text,
          widgets: previous?.syncActive ? previous.widgets : item.widgets || [],
          artifacts: previous?.syncActive ? previous.artifacts : item.artifacts || [],
          cards: previous?.syncActive ? previous.cards || [] : item.cards || [],
          blocks: previous?.syncActive ? previous.blocks || [] : item.blocks || [],
          // The server holds where the questions stand (answered on another device, no longer waited for).
          ask: previous?.syncActive ? previous.ask : readAsk(item.ask) || previous?.ask,
        };
      });
      for (const message of transient) {
        if (message.taskId && !messages.some(saved => saved.taskId === message.taskId && saved.role === message.role)) messages.push(message);
      }
    }
  }

  function fresh() {
    leave();
    conversation = uuid();
    remoteTask = null;
    messages = [];
    shownLimit = PAGE;
    window.showSection("chat");
    render(true);
    renderList();
    setTitle();
    $("chat-input").focus();
  }

  // ----- home -----

  // The empty chat offers at most three things, all the person's own: the last conversation to continue and two recipes (recipes.js). Someone with neither
  // gets one example, so the screen is never a wall of cards.
  function renderHome() {
    const host = $("home-continue");
    host.replaceChildren();
    const last = conversations.find((item) => item.id !== conversation && (item.title || item.preview));
    const recipes = $("recipe-ideas").childElementCount;
    if (last) {
      const chip = R.el("button", "home-idea");
      chip.type = "button";
      chip.append(window.WiqoIcons.icon("arrow.uturn.backward", 13), R.el("span", "home-idea-text", last.title || last.preview));
      chip.title = "Devam et";
      chip.onclick = () => open(last.id);
      host.append(chip);
    } else if (!recipes) {
      const example = "Masaüstündeki PDF'leri bir klasörde topla";
      const chip = R.el("button", "home-idea");
      chip.type = "button";
      chip.append(window.WiqoIcons.icon("sparkle", 13), R.el("span", "home-idea-text", example));
      chip.onclick = () => compose(example);
      host.append(chip);
    }
  }

  // ----- messages -----

  // ----- the thinking timeline (iOS ThinkingTrace) -----

  const WORK_PHASES = new Set(["plan", "tool", "device", "recover", "resume"]);
  const newTrace = () => ({ steps: [], startedAt: Date.now(), endedAt: null, persona: null, didThink: false, failed: false, local: 0 });
  const settled = (label) => label.trim().replace(/[….]+$/, "");

  function closeRunning(trace, state) {
    for (const step of trace.steps) if (step.state === "running") Object.assign(step, { state, endedAt: Date.now() });
  }

  function note(trace, label) {
    label = String(label || "").trim();
    if (!label || trace.endedAt || trace.steps.at(-1)?.label === label) return;
    closeRunning(trace, "done");
    trace.steps.push({ id: `local:${++trace.local}`, phase: "other", label, state: "running", startedAt: Date.now() });
  }

  // A backend `activity` (or a PC step): opens, adopts or closes a line by id.
  function apply(trace, { id, phase, label, state, persona }) {
    if (persona && !trace.endedAt) trace.persona = persona;
    label = String(label || "").trim();
    if (!id || !label) return;
    const existing = trace.steps.find((step) => step.id === id);
    if (existing) {
      if (existing.state === "running" && state !== "running") Object.assign(existing, { state, endedAt: Date.now() });
      return;
    }
    if (trace.endedAt) return;
    const last = trace.steps.at(-1);
    if (last && last.id.startsWith("local:") && last.label === label) {
      Object.assign(last, { id, phase });
      if (state !== "running" && last.state === "running") Object.assign(last, { state, endedAt: Date.now() });
      return;
    }
    if (state === "running") closeRunning(trace, "done");
    trace.steps.push({ id, phase: phase || "other", label, state, startedAt: Date.now(), endedAt: state === "running" ? null : Date.now() });
  }

  function finishTrace(trace, failed) {
    if (!trace || trace.endedAt) return;
    closeRunning(trace, failed ? "failed" : "done");
    trace.failed = failed;
    trace.endedAt = Date.now();
  }

  const duration = (ms) => {
    const seconds = Math.max(1, Math.round(ms / 1000));
    if (seconds < 60) return `${seconds} sn`;
    const minutes = Math.floor(seconds / 60);
    return seconds % 60 ? `${minutes} dk ${seconds % 60} sn` : `${minutes} dk`;
  };

  const showsTimeline = (trace) => trace.steps.some((step) => WORK_PHASES.has(step.phase)) || trace.steps.length >= 3;

  function summaryOf(trace) {
    const time = duration((trace.endedAt || Date.now()) - trace.startedAt);
    if (!showsTimeline(trace) && trace.didThink) return `${time} düşündü`;
    if (trace.failed || trace.steps.some((step) => step.state === "failed")) return `${trace.steps.length} adım · ${time} · bir adım tamamlanamadı`;
    return `${trace.steps.length} adımda tamamlandı · ${time}`;
  }

  function traceNode(trace, live) {
    if (live && !trace.endedAt) {
      const row = R.el("div", "trace live");
      const current = [...trace.steps].reverse().find((step) => step.state === "running");
      row.append(R.el("span", "pulse"), R.el("span", "shimmer", current ? current.label : trace.didThink ? "Düşünüyor…" : "Hazırlanıyor…"));
      return row;
    }
    if (!trace.steps.length && !trace.didThink) return null;
    if (!showsTimeline(trace) && !trace.didThink) return null;
    const details = R.el("details", "trace");
    const summary = R.el("summary");
    summary.append(window.WiqoIcons.icon("chevron.right", 11, 0.3, "trace-chevron"), R.el("span", "", summaryOf(trace)));
    details.append(summary);
    const list = R.el("div", "trace-steps");
    for (const step of trace.steps) {
      const row = R.el("div", `trace-step ${step.state}`);
      const mark = step.state === "running" ? R.el("span", "spinner tiny") : window.WiqoIcons.icon(step.state === "failed" ? "exclamationmark.circle.fill" : "checkmark.circle.fill", 13);
      row.append(mark, R.el("span", "", settled(step.label)));
      list.append(row);
    }
    details.append(list);
    return details;
  }

  function context(message, latest) {
    return {
      latest,
      toast,
      send: (text) => send(text),
      answer: (option, taskId, questionId) => send(option, { taskId, questionId }),
      retry: () => {
        const lastUser = [...messages].reverse().find((item) => item.role === "user");
        if (lastUser) send(lastUser.text);
      },
    };
  }

  // What a tap on a card does (the same actions the phones run): `send` and `event` are a new turn, the rest happen here.
  // A card answered once (`once`, or a form/choice sent) takes no second answer: the same rule as iOS handleCardAction and Android cardAction.
  const settledCards = new Set();
  // ----- questions Wiqo asks (the shared AskSet, the same iOS and Android draw) -----

  /** A question set from the server when it has the fields every app relies on; anything else is left out and never fails the answer it came with. */
  function readAsk(value) {
    if (!value || typeof value.id !== "string" || !Array.isArray(value.questions) || !value.questions.length) return undefined;
    if (!["open", "answered", "expired"].includes(value.state)) return undefined;
    const fine = value.questions.every((q) => q && typeof q.id === "string" && typeof q.question === "string" && Array.isArray(q.options)
      && q.options.every((option) => typeof option?.label === "string"));
    return fine ? value : undefined;
  }

  /** The answers in words, as the server says them (schema/asks.ts answerText): one question reads as its answer alone, several as "soru → cevap". */
  function askWords(set, answers) {
    const said = (answer) => answer ? [...answer.selected, ...(answer.other ? [answer.other] : [])].filter(Boolean).join(", ") : "";
    if (set.questions.length === 1) return said(answers.find((answer) => answer.questionId === set.questions[0].id));
    return set.questions.map((q) => `${q.question} → ${said(answers.find((answer) => answer.questionId === q.id)) || "(cevapsız)"}`).join("\n");
  }

  /** One card for every question: options to tap (one, or several), the person's own words where allowed, "Gönder" once each has an answer. */
  function askCard(message, latest) {
    const ask = message.ask;
    const settledAsk = ask.state !== "open" || !latest || turn !== null;
    const chosen = {};
    const other = {};
    const card = R.el("div", "ask-card");
    const answers = () => ask.questions.map((q) => {
      const words = (other[q.id] || "").trim();
      return { questionId: q.id, selected: chosen[q.id] || [], ...(q.allowOther && words ? { other: words } : {}) };
    });
    const complete = () => answers().every((answer) => answer.selected.length || answer.other);
    let sendButton = null;
    const refresh = () => { if (sendButton) sendButton.disabled = !complete(); };
    for (const q of ask.questions) {
      const given = (ask.answers || []).find((answer) => answer.questionId === q.id);
      const box = R.el("div", "ask-question");
      if (q.header) box.append(R.el("div", "ask-header", q.header.toLocaleUpperCase("tr")));
      if (ask.questions.length > 1 || (message.text || "").trim() !== q.question.trim()) box.append(R.el("div", "ask-text", q.question));
      if (q.multiSelect && q.options.length && !settledAsk) box.append(R.el("div", "muted small", "Birden çok seçebilirsin"));
      const optionNodes = [];
      for (const option of q.options) {
        const node = R.el("button", "ask-option");
        node.type = "button";
        node.setAttribute("role", q.multiSelect ? "checkbox" : "radio");
        node.append(R.el("span", "ask-label", option.label));
        if (option.description) node.append(R.el("span", "ask-option-detail muted small", option.description));
        const picked = () => settledAsk ? Boolean(given?.selected.includes(option.label)) : (chosen[q.id] || []).includes(option.label);
        const paint = () => { node.classList.toggle("on", picked()); node.setAttribute("aria-checked", String(picked())); };
        node.disabled = settledAsk;
        node.onclick = () => {
          const list = chosen[q.id] || [];
          chosen[q.id] = q.multiSelect ? (list.includes(option.label) ? list.filter((item) => item !== option.label) : [...list, option.label])
            : (list.length === 1 && list[0] === option.label ? [] : [option.label]);
          for (const paintOne of optionNodes) paintOne();
          refresh();
        };
        paint();
        optionNodes.push(paint);
        box.append(node);
      }
      if (settledAsk) {
        if (given?.other) box.append(R.el("div", "ask-other-given", given.other));
      } else if (q.allowOther) {
        const input = R.el("textarea", "ask-input");
        input.rows = 1;
        input.placeholder = q.options.length ? "Ya da kendi cevabını yaz" : "Cevabını yaz";
        input.oninput = () => { other[q.id] = input.value; refresh(); };
        box.append(input);
      }
      card.append(box);
    }
    if (!settledAsk) {
      sendButton = R.button("Gönder", "primary", () => {
        if (turn !== null || message.ask.state !== "open") return;
        const given = answers();
        const reply = { askId: ask.id, answers: given };
        // The card shows the answers at once; they go as the next message in words with the AskReply the server checks.
        message.ask = { ...ask, state: "answered", answers: given };
        send(askWords(ask, given) || "Cevapladım", { askReply: reply });
      });
      sendButton.disabled = true;
      card.append(sendButton);
    } else if (ask.state === "expired") card.append(R.el("div", "muted small", "Bu soru artık beklenmiyor."));
    return card;
  }

  function cardAction(action, docId, nodeId, values) {
    if (settledCards.has(docId)) return undefined;
    switch (action.type) {
      case "send":
        if (action.once) settledCards.add(docId);
        return send(action.text);
      case "event": {
        // A silent event is for the card itself; it never goes to the chat.
        if (action.delivery === "silent") return undefined;
        // Fixed values first; the card's inputs fill in the names the action did not set.
        const merged = [...(action.values || [])];
        for (const value of values || []) if (!merged.some((item) => item.name === value.name)) merged.push(value);
        if (action.once || nodeId) settledCards.add(docId);
        return send(action.label || "Kartı yanıtladım", { uiEvent: { docId, ...(nodeId ? { nodeId } : {}), name: action.name, values: merged } });
      }
      case "open_url": return /^https:\/\//i.test(action.url) && R.openLink(action.url);
      case "copy": return navigator.clipboard.writeText(action.text).then(() => toast("Kopyalandı.")).catch(() => {});
      case "share": return navigator.clipboard.writeText([action.text, action.url].filter(Boolean).join("\n")).then(() => toast("Panoya kopyalandı.")).catch(() => {});
      case "dial": return R.openLink(`tel:${String(action.number).replace(/[^+\d]/g, "")}`);
      case "open_map": return R.openLink(`https://www.google.com/maps/search/?api=1&query=${encodeURIComponent(action.query ?? `${action.lat},${action.lng}`)}`);
      case "stop_task": return invoke("chat_cancel", { task: action.taskId || task, conversation }).catch(() => {});
      case "retry": return context(null, true).retry();
      default: return undefined;
    }
  }

  const userRows = new WeakMap();

  function messageNode(message, index) {
    const latest = index === messages.length - 1;
    if (message.role === "user") {
      const cached = userRows.get(message);
      if (cached) return cached;
      const row = R.el("div", "msg user");
      const bubble = R.el("div", "bubble", message.text);
      if (message.images?.length) {
        const thumbs = R.el("div", "thumbs");
        for (const image of message.images) {
          const img = R.el("img");
          img.src = image;
          thumbs.append(img);
        }
        row.append(thumbs);
      }
      row.append(bubble);
      userRows.set(message, row);
      return row;
    }
    return assistantRow(message, latest);
  }

  // An assistant message is four parts kept apart (the thinking trace, the text, the cards, the tools), each redrawn only when its own content changed:
  // a streamed word used to rebuild the whole conversation, so pictures reloaded, cards flashed and the page seemed to refresh on its own.
  function assistantPartNodes(message, latest, live) {
    const parts = { trace: [], text: [], cards: [], tools: [] };
    // A message with a background task has one activity log, inside the task card: the turn's lines go there, above the task's steps.
    const taskLog = !live && message.trace?.endedAt && (message.tasks || []).some((task) => task.type === "agent_task");
    if (message.trace && !taskLog) {
      const node = traceNode(message.trace, live);
      if (node) parts.trace.push(node);
    }
    // What the model said before it went to work, one line each in order (the stream's `note`, as on the phones).
    for (const line of message.notes || []) parts.trace.push(R.el("div", "msg-said", line));
    const cards = message.cards || [];
    const drawn = new Set();
    const ctx = context(message, latest);
    if (!live && (message.blocks || []).length) {
      // The reply in the order the server set: text, cards and files where the model put them.
      const files = new Map((message.artifacts || []).map((artifact) => [artifact.artifactId || artifact.id, artifact]));
      for (const block of [...message.blocks].sort((a, b) => a.order - b.order)) {
        if (block.type === "markdown" && block.text) parts.text.push(R.markdown(block.text, false));
        else if (block.type === "ui") { const doc = cards.find((item) => item.id === block.docId); if (doc) { parts.text.push(window.WiqoCards.card(doc, cardAction)); drawn.add(doc.id); } }
        else if (block.type === "artifact" && files.has(block.artifactId)) { parts.text.push(R.artifactCard(files.get(block.artifactId), ctx)); drawn.add(`file:${block.artifactId}`); }
      }
    } else if (message.text && (live || !cards.some((doc) => doc.textMode === "only"))) parts.text.push(R.markdown(message.text, live));
    // A card that is the whole answer (a reminder set up, a receipt) stands for the words beside it, as on the phones.
    for (const doc of cards) if (!drawn.has(doc.id)) parts.cards.push(window.WiqoCards.card(doc, cardAction));
    const replaced = new Set((message.widgets || []).map((widget) => widget.replaces).filter(Boolean));
    // A file is drawn once: the server sends it as a file of the reply and also as a card of the same file.
    const filed = new Set((message.artifacts || []).map((artifact) => artifact.artifactId || artifact.id).filter(Boolean));
    for (const widget of message.widgets || []) {
      if (widget.widgetId && replaced.has(widget.widgetId)) continue;
      if (widget.type === "artifact" && filed.has(widget.artifactId || widget.id)) continue;
      const node = R.widget(widget, ctx);
      if (node) parts.cards.push(node);
    }
    for (const artifact of message.artifacts || []) if (!drawn.has(`file:${artifact.artifactId || artifact.id}`)) parts.cards.push(R.artifactCard(artifact, ctx));
    for (const confirmation of message.confirmations || []) {
      parts.cards.push(R.widget({ type: "approval", title: confirmation.title || confirmation.summary, detail: confirmation.message || confirmation.detail, confirmationId: confirmation.id, details: confirmation.details, expiresAt: confirmation.expiresAt }, ctx));
    }
    for (const taskCard of message.tasks || []) {
      const turnLines = taskLog && taskCard.type === "agent_task" ? message.trace.steps.map((step) => ({ label: settled(step.label), state: step.state })) : [];
      const node = R.widget(turnLines.length ? { ...taskCard, turnLines } : taskCard, ctx);
      if (node) parts.cards.push(node);
    }
    if (message.ask && !live) parts.cards.push(askCard(message, latest));
    if (message.location) parts.cards.push(locationCard(message));
    if (message.note) parts.cards.push(R.el("div", "msg-note", message.note));
    if (!live && message.text) {
      const tools = R.el("div", "msg-tools");
      const copy = R.button("", "icon-button", async () => {
        try {
          await navigator.clipboard.writeText(message.text);
          toast("Kopyalandı.");
        } catch { /* clipboard off */ }
      });
      copy.title = "Kopyala";
      copy.append(window.WiqoIcons.icon("doc.on.doc", 14));
      tools.append(copy);
      const asked = messages[messages.indexOf(message) - 1];
      if (message.role === "assistant" && asked?.role === "user" && window.WiqoDiscover) {
        const share = R.button("", "icon-button", () => window.WiqoDiscover.publishTask(asked.text, message.text));
        share.title = "Wiqo'da paylaş";
        share.append(window.WiqoIcons.icon("square.and.arrow.up", 14));
        tools.append(share);
      }
      if (latest) {
        const again = R.button("", "icon-button", () => context(message, true).retry());
        again.title = "Yeniden oluştur";
        again.append(window.WiqoIcons.icon("arrow.clockwise", 14));
        tools.append(again);
      }
      parts.tools.push(tools);
    }
    return parts;
  }

  /** What decides how each part looks: when it is the same as last time, the part is left alone. */
  function partSignatures(message, latest, live) {
    return {
      trace: JSON.stringify([message.trace?.steps?.map((step) => [step.id, step.state, step.label]), message.trace?.endedAt, message.trace?.failed, live, message.notes]),
      text: `${live ? 1 : 0}|${message.error ? 1 : 0}|${message.text || ""}|${live ? "" : JSON.stringify([message.blocks, message.blocks?.length ? message.cards : null])}`,
      cards: JSON.stringify([message.ask, message.cards, message.widgets, (message.artifacts || []).map((artifact) => artifact.artifactId || artifact.id), message.confirmations, message.tasks, message.location, message.note, latest]),
      tools: `${!live && message.text ? 1 : 0}|${latest ? 1 : 0}|${message.text || ""}`
    };
  }

  const rowCache = new WeakMap();

  function assistantRow(message, latest) {
    const live = latest && turn !== null;
    let entry = rowCache.get(message);
    if (!entry) {
      const row = R.el("div", "msg assistant");
      const parts = {};
      for (const name of ["trace", "text", "cards", "tools"]) {
        parts[name] = R.el("div", "part");
        row.append(parts[name]);
      }
      entry = { row, parts, sig: {} };
      rowCache.set(message, entry);
    }
    entry.row.classList.toggle("error", Boolean(message.error));
    const signatures = partSignatures(message, latest, live);
    const stale = Object.keys(signatures).filter((name) => entry.sig[name] !== signatures[name]);
    if (stale.length > 0) {
      const nodes = assistantPartNodes(message, latest, live);
      for (const name of stale) {
        entry.parts[name].replaceChildren(...nodes[name]);
        entry.sig[name] = signatures[name];
      }
    }
    return entry.row;
  }

  // The server's held steps are asked in the one permission card (ask.js), not in the message.
  function askFor(confirmations) {
    for (const confirmation of confirmations) {
      window.WiqoAsk?.confirm({ id: confirmation.id, title: confirmation.title || confirmation.summary, detail: confirmation.message || confirmation.detail, expiresAt: confirmation.expiresAt, details: confirmation.details });
    }
  }

  // ----- "where are you" (the weather) -----
  // First this computer's own location (macOS asks for the permission the first time), turned into a city here; only the city is sent.
  // When there is none (refused, off, Windows) the card asks for it.

  async function sendCity(reply, city) {
    const place = reply.location;
    place.state = "sending";
    render();
    try {
      await invoke("continue_location", { requestId: place.requestId, city: city || null });
      place.state = "sent";
      place.city = city || "";
    } catch (error) {
      place.state = "ask";
      place.error = String(error);
    }
    render();
  }

  async function locate(reply, requestId, prompt) {
    if (!requestId || reply.location) return;
    reply.location = { requestId, prompt: prompt || "Hangi şehir için bakayım?", state: "locating" };
    render();
    let city = null;
    try {
      city = await invoke("current_city");
    } catch { /* no location */ }
    if (city) return sendCity(reply, city);
    reply.location.state = "ask";
    render();
  }

  function locationCard(message) {
    const place = message.location;
    const box = R.el("div", "place-card");
    const head = R.el("div", "place-head");
    head.append(window.WiqoIcons.icon("location", 14));
    if (place.state === "locating") {
      head.append(R.el("span", "", "Konumun bulunuyor…"));
      box.append(head);
      return box;
    }
    if (place.state === "sent" || place.state === "sending") {
      head.append(R.el("span", "", place.state === "sending" ? "Gönderiliyor…" : place.city ? `Şehir: ${place.city}` : "Şehirsiz devam edildi"));
      box.append(head);
      return box;
    }
    head.append(R.el("span", "", place.prompt));
    box.append(head);
    const form = R.el("form", "place-form");
    const field = R.el("input");
    field.type = "text";
    field.placeholder = "Şehir, ör. İstanbul";
    field.maxLength = 120;
    field.value = place.draft || "";
    field.oninput = () => (place.draft = field.value);
    const go = R.el("button", "primary small", "Gönder");
    go.type = "submit";
    const skip = R.button("Şehirsiz devam", "link small", () => sendCity(message, null));
    form.append(field, go, skip);
    form.onsubmit = (event) => {
      event.preventDefault();
      if (field.value.trim()) sendCity(message, field.value.trim());
    };
    box.append(form);
    if (place.error) box.append(R.el("div", "place-error", place.error));
    requestAnimationFrame(() => field.focus());
    return box;
  }

  function render(scrollToEnd) {
    const scroller = $("chat-scroll");
    const atBottom = scrollToEnd || scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
    // The rows of the conversation stay in place; only the ones whose content changed redraw their changed parts (see assistantRow).
    const box = $("chat-messages");
    // A long conversation draws its last messages; scrolling to the top draws the ones before (showOlder).
    const start = Math.max(0, messages.length - shownLimit);
    $("chat-older").hidden = start === 0;
    const rows = messages.slice(start).map(messageNode);
    rows.forEach((row, position) => { if (box.children[position] !== row) box.insertBefore(row, box.children[position] ?? null); });
    while (box.children.length > rows.length) box.lastElementChild.remove();
    $("chat-empty").hidden = messages.length > 0;
    const canResume = interruptedTask?.taskId === remoteTask && interruptedTask?.conversation === conversation;
    $("chat-send").hidden = turn !== null || (remoteTask !== null && !canResume) || remoteAgent !== null;
    $("chat-stop").hidden = turn === null && remoteTask === null && remoteAgent === null;
    if (atBottom) scroller.scrollTop = scroller.scrollHeight;
    renderSide();
  }

  const PAGE = 40;
  let shownLimit = PAGE;

  function showOlder() {
    if (messages.length <= shownLimit) return;
    const scroller = $("chat-scroll");
    const fromBottom = scroller.scrollHeight - scroller.scrollTop;
    shownLimit += PAGE;
    render();
    scroller.scrollTop = scroller.scrollHeight - fromBottom;
  }
  $("chat-older").onclick = showOlder;
  $("chat-scroll").addEventListener("scroll", () => { if ($("chat-scroll").scrollTop < 60 && !$("chat-older").hidden) showOlder(); }, { passive: true });

  // Streaming text re-renders at most once a frame.
  function queueRender() {
    if (renderQueued) return;
    renderQueued = true;
    requestAnimationFrame(() => {
      renderQueued = false;
      render();
    });
  }

  let sideSignature = "";

  function renderSide() {
    const steps = messages.flatMap((message) => message.steps || []).slice(-12);
    const signature = JSON.stringify([steps.map((step) => [step.summary, step.status]), messages.flatMap((message) => [...(message.artifacts || []), ...(message.widgets || []).filter((widget) => widget.type === "artifact")]).map((file) => file.artifactId || file.id)]);
    if (signature === sideSignature) return;
    sideSignature = signature;
    const box = $("right-steps");
    box.replaceChildren();
    if (!steps.length) box.append(R.el("div", "muted small", "Henüz yok"));
    for (const step of steps.reverse()) {
      const row = R.el("div", `side-item ${R.toneOf(step.status)}`);
      row.append(R.el("div", "ellipsis", step.summary || "PC adımı"), R.el("div", "muted small", R.statusLabel(step.status)));
      box.append(row);
    }
    const files = messages.flatMap((message) => [...(message.artifacts || []), ...(message.widgets || []).filter((widget) => widget.type === "artifact")]);
    const list = $("right-files");
    list.replaceChildren();
    if (!files.length) list.append(R.el("div", "muted small", "Henüz yok"));
    for (const file of files.slice(-8).reverse()) {
      const id = file.artifactId || file.id;
      const row = R.button("", "side-item file", async () => {
        try {
          await invoke("artifact_save", { id, filename: file.filename || file.title || "Wiqo dosyası", open: true });
        } catch (error) {
          toast(String(error), "bad");
        }
      });
      row.append(R.el("div", "ellipsis", file.title || file.filename || "Dosya"));
      list.append(row);
    }
  }

  // ----- sending -----

  async function send(text, answer) {
    const message = String(text || "").trim();
    const resume = interruptedTask?.conversation === conversation && /^devam et$/iu.test(message)
      ? interruptedTask.taskId : null;
    if ((!message && !pending.length) || turn || (remoteTask && remoteTask !== resume) || remoteAgent) return;
    interruptedTask = null;
    window.showSection("chat");
    if (isGroup()) return sendGroup(message);
    const history = messages.slice(-16).map((item) => ({ role: item.role, content: String(item.text).slice(0, 4000) }));
    const attachments = pending.map(({ name, mimeType, dataBase64 }) => ({ name, mimeType, dataBase64 }));
    messages.push({ role: "user", text: message || "Bu görselleri incele.", images: pending.map((item) => `data:${item.mimeType};base64,${item.dataBase64}`) });
    messages.push({ role: "assistant", text: "", steps: [], widgets: [], artifacts: [], cards: [], blocks: [], confirmations: [], tasks: [], trace: newTrace() });
    pending = [];
    renderAttachments();
    turn = uuid();
    render(true);
    const mission = answer ? null : composedMission;
    composedMission = null;
    await invoke("chat_send", {
      turn,
      conversation,
      history,
      message: message || "Bu görselleri incele.",
      taskId: answer?.taskId || resume,
      questionId: answer?.questionId || null,
      attachments,
      mission,
      cards: { ui: window.WiqoCards.capabilities, ...(answer?.uiEvent ? { uiEvent: answer.uiEvent } : {}), ...(answer?.askReply ? { askReply: answer.askReply } : {}), ...(answer?.spoken ? { spoken: true } : {}) },
    });
  }

  // A group turn: the people it is for answer one after the other, each as a message headed with their name.
  async function sendGroup(text) {
    if (!text) return;
    window.showSection("chat");
    messages.push({ role: "user", text });
    turn = uuid();
    groupLive = new Map();
    render(true);
    try {
      await invoke("thread_send", { turn, thread: conversation, message: text });
    } catch (error) {
      turn = null;
      messages.push({ role: "assistant", text: `_${String(error)}_`, steps: [], widgets: [], artifacts: [], confirmations: [], tasks: [] });
      render(true);
    }
  }

  let groupLive = new Map();
  const groupMessage = (agentId, text) => ({ role: "assistant", agentId, text: `**${members.get(agentId) || "Ajan"}**\n\n${text}`, steps: [], widgets: [], artifacts: [], confirmations: [], tasks: [] });

  function applyRunSync(sync, hydrate = true) {
    if (sync.type !== "snapshot") return;
    if (Number.isInteger(sync.cursor) && sync.cursor < latestSync?.cursor) return;
    latestSync = sync;
    if (Array.isArray(sync.conversations)) { conversations = sync.conversations; renderList(); }
    const latestRows = new Map();
    for (const row of sync.requests || []) {
      if (row.conversationId === conversation && !latestRows.has(row.taskId)) latestRows.set(row.taskId, row);
    }
    const rows = [...latestRows.values()];
    const summary = (sync.conversations || []).find(item => item.id === conversation);
    const historyKey = JSON.stringify([conversation, summary?.updatedAt, summary?.turnCount, rows.map(row => [row.requestId, row.status])]);
    if (hydrate && !turn && summary && historyKey !== syncHistoryKey) { syncHistoryKey = historyKey; open(conversation, true); }
    remoteTask = null;
    remoteAgent = null;
    for (const row of rows.slice().reverse()) {
      if (turn && row.taskId === task) {
        if (row.cancelled) invoke("chat_cancel", { task, conversation });
        continue;
      }
      const response = row.response || {};
      const outcome = response.outcome?.state;
      const cancelled = Boolean(row.cancelled || outcome === "cancelled");
      const failed = row.status === "failed" || outcome === "failed" || outcome === "unknown";
      const active = !cancelled && !outcome && ["running", "awaiting_backend_confirmation", "awaiting_weather_location"].includes(row.status);
      let reply = messages.find(message => message.role === "assistant" && message.requestId === row.requestId)
        || messages.find(message => message.role === "assistant" && message.taskId === row.taskId);
      if (!reply) {
        if (!active) continue;
        messages.push({ role: "user", text: row.goal || "Görev", taskId: row.taskId });
        reply = { role: "assistant", text: "", taskId: row.taskId, requestId: row.requestId, steps: [], widgets: [], artifacts: [], confirmations: [], tasks: [], trace: newTrace() };
        messages.push(reply);
      }
      const seq = response.seq;
      const sameRequest = reply.requestId === row.requestId;
      const stale = (reply.revision || 0) > row.revision
        || (sameRequest && Number.isInteger(seq) && seq < (reply.syncSeq || 0))
        || (reply.cancelled && !cancelled)
        || (sameRequest && reply.syncTerminal && active);
      if (stale) {
        if (reply.syncActive) remoteTask = row.taskId;
        continue;
      }
      // A run this window's own agent finished: its words stand. Only that run's finished record may replace them (the turn that handed it over
      // still says "çalışıyorum…", and a snapshot taken a moment before the end shows the run as running with no text).
      if (reply.localRun && row.requestId !== reply.localRun && reply.requestId !== reply.localRun) continue;
      if (reply.localRun && row.requestId === reply.localRun && active) continue;
      if (!sameRequest) {
        reply.syncSeq = undefined;
        reply.syncGapAt = undefined;
        if (active) reply.trace = newTrace();
      }
      reply.revision = row.revision;
      reply.syncActive = active;
      reply.syncTerminal = !active && outcome !== "paused";
      if (Number.isInteger(seq)) {
        reply.syncSeq = seq;
        if (seq >= reply.syncGapAt) reply.syncGapAt = undefined;
      }
      reply.error = failed;
      reply.trace ||= newTrace();
      reply.requestId = row.requestId;
      reply.taskId = row.taskId;
      reply.cancelled = cancelled;
      if (typeof response.reply === "string" && (!response.truncated || !reply.text)) reply.text = response.reply;
      if (response.widgets) reply.widgets = response.widgets;
      if (response.artifacts) reply.artifacts = response.artifacts;
      if (response.cards) reply.cards = response.cards;
      if (response.blocks) reply.blocks = response.blocks;
      if (response.steps || (Number.isInteger(seq) && !response.truncated)) reply.steps = response.steps || [];
      reply.confirmations = active ? response.backendConfirmations || [] : [];
      if (response.agentTask) {
        reply.tasks = [{ ...response.agentTask, type: "agent_task" }];
        if (response.agentTask.status === "running") remoteAgent = response.agentTask.id;
      }
      if (active) remoteTask = row.taskId;
      else {
        finishTrace(reply.trace, failed || cancelled || outcome === "paused");
        if (cancelled) reply.note = "Görev durduruldu.";
        if (outcome === "paused") reply.note = "Görev duraklatıldı.";
      }
    }
    render();
  }

  function applyRunEvent(reply, sync) {
    if (reply.cancelled || reply.syncTerminal) return;
    const { seq, event } = sync;
    if (Number.isInteger(seq)) {
      const previous = reply.syncSeq || 0;
      if (seq <= previous) return;
      if (reply.syncGapAt || seq !== previous + 1) {
        reply.syncGapAt = Math.max(reply.syncGapAt || 0, seq);
        return;
      }
      reply.syncSeq = seq;
    } else if (Number.isInteger(reply.syncSeq) || reply.syncGapAt) {
      return;
    }
    applyChatEvent(reply, event, false);
  }

  listen("wiqo", (event) => {
    const payload = event.payload;
    if (payload.type === "runSync") {
      if (payload.account !== syncAccount) return;
      const sync = payload.event;
      if (sync.type === "snapshot") applyRunSync(sync);
      else if (sync.type === "copilot" && sync.conversationId === conversation && !(turn && sync.taskId === task)) {
        const reply = messages.find(message => message.role === "assistant" && message.requestId === sync.requestId);
        if (reply) applyRunEvent(reply, sync);
      }
      return;
    }
    if (payload.type === "thread" && turn && payload.turn === turn && payload.thread === conversation) {
      const data = payload.event;
      switch (data.type) {
        case "agent_typing":
          if (!groupLive.has(data.agentId)) { const live = groupMessage(data.agentId, "…"); groupLive.set(data.agentId, { live, text: "" }); messages.push(live); }
          break;
        case "agent_delta": {
          const entry = groupLive.get(data.agentId);
          if (entry) { entry.text += data.text; Object.assign(entry.live, groupMessage(data.agentId, entry.text)); }
          break;
        }
        case "agent_idle": {
          const entry = groupLive.get(data.agentId);
          if (entry) messages = messages.filter((item) => item !== entry.live);
          groupLive.delete(data.agentId);
          break;
        }
        case "agent_message": {
          const entry = groupLive.get(data.agentId);
          if (entry) Object.assign(entry.live, groupMessage(data.agentId, data.content));
          else messages.push(groupMessage(data.agentId, data.content));
          groupLive.delete(data.agentId);
          break;
        }
        case "system_note": messages.push({ role: "assistant", text: `_${data.text}_`, steps: [], widgets: [], artifacts: [], confirmations: [], tasks: [] }); break;
        case "error": messages.push({ role: "assistant", text: `_${data.message}_`, steps: [], widgets: [], artifacts: [], confirmations: [], tasks: [] }); break;
        case "turnEnd": turn = null; groupLive = new Map(); break;
        default: break;
      }
      queueRender();
      return;
    }
    if (payload.type !== "chat" || payload.turn !== turn) return;
    const reply = messages[messages.length - 1];
    applyChatEvent(reply, payload.event, true);
  });

  function applyChatEvent(reply, data, local) {
    switch (data.type) {
      case "task":
        reply.taskId = data.taskId;
        if (local) task = data.taskId;
        break;
      case "activity":
        if (data.activity) apply(reply.trace, data.activity);
        break;
      case "status":
        note(reply.trace, data.text);
        break;
      case "thinking":
        reply.trace.didThink = true;
        break;
      case "location_required":
        note(reply.trace, "Konum gerekiyor");
        if (local) locate(reply, data.requestId, data.prompt);
        else reply.location = { requestId: data.requestId, prompt: data.prompt || "Hangi şehir için bakayım?", state: "ask" };
        break;
      case "delta":
        reply.text += data.text || "";
        return queueRender();
      case "reset":
        reply.text = "";
        break;
      case "step_update": {
        const index = reply.steps.findIndex((step) => step.id === data.step.id);
        if (index >= 0) reply.steps[index] = { ...reply.steps[index], ...data.step };
        else reply.steps.push(data.step);
        const state = data.step.status === "running" ? "running" : (data.step.status === "completed" || data.step.status === "succeeded") ? "done" : "failed";
        apply(reply.trace, { id: `pc:${data.step.id}`, phase: "device", label: data.step.summary || "PC adımı", state });
        break;
      }
      case "widget_update":
        if (data.widget) {
          const index = reply.widgets.findIndex((widget) => widget.widgetId && widget.widgetId === data.widget.widgetId);
          if (index >= 0) reply.widgets[index] = data.widget;
          else reply.widgets.push(data.widget);
        }
        break;
      case "ui":
      case "ui_patch":
        reply.cards = window.WiqoCards.applyEvent(reply.cards || [], data);
        return queueRender();
      case "note": {
        // The text streamed so far was what the model said before calling its tools: it becomes a line of its own.
        const line = String(data.text || "").trim();
        if (!line) break;
        reply.text = "";
        reply.notes ||= [];
        if (reply.notes[reply.notes.length - 1] !== line) reply.notes.push(line);
        break;
      }
      case "pc_approval_settled": {
        // Answered on another device, or its time ran out: the card here takes no more answers.
        const id = String(data.id || "").toLowerCase();
        reply.confirmations = (reply.confirmations || []).filter((item) => String(item.id).toLowerCase() !== id);
        window.WiqoAsk?.settled?.(data.id);
        break;
      }
      case "confirmation_needed":
        reply.confirmations = data.backendConfirmations || [];
        askFor(reply.confirmations);
        break;
      case "done":
        if (data.localRun) reply.localRun = data.localRun;
        if (data.reply) reply.text = data.reply;
        // A line said before the work that the answer says again whole is drawn once, as the answer (the phones do the same).
        if (reply.notes?.length && reply.text) {
          const plain = (text) => String(text).toLocaleLowerCase("tr").split(/[^\p{L}\p{N}]+/u).filter(Boolean).join(" ");
          const answer = plain(reply.text);
          reply.notes = reply.notes.filter((line) => !plain(line) || !answer.includes(plain(line)));
        }
        if (data.widgets) reply.widgets = data.widgets;
        if (data.artifacts) reply.artifacts = data.artifacts;
        if (Array.isArray(data.cards)) reply.cards = data.cards;
        if (Array.isArray(data.blocks)) reply.blocks = data.blocks;
        reply.ask = readAsk(data.ask);
        if (data.backendConfirmations) { reply.confirmations = data.backendConfirmations; askFor(reply.confirmations); }
        reply.tasks = ["agentTask", "projectTask", "deferredTask", "actTask"]
          .filter((key) => data[key] && typeof data[key] === "object")
          .map((key) => ({ ...data[key], type: { agentTask: "agent_task", projectTask: "project_task", deferredTask: "deferred_task", actTask: "act_task" }[key] }));
        if (data.outcome?.state === "failed" || data.outcome?.state === "unknown") reply.error = true;
        if (data.outcome?.state === "cancelled") { reply.cancelled = true; reply.note = "Görev durduruldu."; }
        if (data.outcome?.state === "paused") reply.note = "Görev duraklatıldı.";
        if (!data.outcome && !reply.text && !reply.widgets.length && !reply.artifacts.length && !(reply.cards || []).length && !(data.steps || []).length) reply.text = "Tamam.";
        break;
      case "error":
        reply.error = true;
        reply.text = data.message || "İstek tamamlanamadı.";
        break;
      case "turnEnd":
        if (data.error) {
          reply.error = true;
          reply.note = data.error;
        }
        finishTrace(reply.trace, Boolean(reply.error));
        if (local) { turn = null; task = null; window.dispatchEvent(new CustomEvent("wiqo-reply", { detail: { text: reply.text || "", error: Boolean(reply.error) } })); }
        loadConversations();
        if (latestSync) applyRunSync(latestSync);
        break;
    }
    render();
  }

  // ----- composer -----

  const input = $("chat-input");
  function autosize() {
    input.style.height = "auto";
    input.style.height = `${Math.min(input.scrollHeight, 220)}px`;
  }
  input.addEventListener("input", autosize);
  // Emptied, the box no longer holds the Mission's words.
  input.addEventListener("input", () => { if (!input.value.trim()) composedMission = null; });
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      $("chat-form").requestSubmit();
    }
  });
  $("chat-form").onsubmit = (event) => {
    event.preventDefault();
    const text = input.value;
    input.value = "";
    autosize();
    send(text);
  };
  $("chat-stop").onclick = async () => {
    const reply = messages[messages.length - 1];
    if (reply?.trace) note(reply.trace, "Durduruluyor");
    render();
    if (isGroup()) await invoke("thread_stop", { thread: conversation });
    else if (remoteAgent) await invoke("work_cancel", { task: remoteAgent });
    else if (task || remoteTask) await invoke("chat_cancel", { task: task || remoteTask, conversation });
  };
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && turn && task) $("chat-stop").click();
  });

  function renderAttachments() {
    const box = $("chat-attachments");
    box.replaceChildren();
    box.hidden = pending.length === 0;
    pending.forEach((item, index) => {
      const chip = R.el("div", "attachment");
      const img = R.el("img");
      img.src = `data:${item.mimeType};base64,${item.dataBase64}`;
      chip.append(img, R.button("×", "remove", () => {
        pending.splice(index, 1);
        renderAttachments();
      }));
      box.append(chip);
    });
  }

  $("chat-file").onchange = async (event) => {
    for (const file of [...event.target.files].slice(0, 4 - pending.length)) {
      if (file.size > 6 * 1024 * 1024) {
        toast(`${file.name} çok büyük (en çok 6 MB).`, "bad");
        continue;
      }
      const dataBase64 = await new Promise((resolve) => {
        const reader = new FileReader();
        reader.onload = () => resolve(String(reader.result).split(",")[1] || "");
        reader.readAsDataURL(file);
      });
      pending.push({ name: file.name, mimeType: file.type || "image/png", dataBase64 });
    }
    event.target.value = "";
    renderAttachments();
  };

  window.addEventListener("wiqo-home", renderHome);
  $("new-chat").onclick = fresh;
  $("search").addEventListener("input", renderList);
  window.addEventListener("wiqo-section", () => {
    renderList();
    setTitle();
  });
  async function refreshAccount() {
    const generation = ++accountGeneration;
    const email = await invoke("chat_account");
    if (generation !== accountGeneration) return;
    syncAccount = email;
    window.WiqoCache.account(email);
    if (email) loadConversations();
    if (email) offerInterrupted();
  }
  // Work that requires the person's input can be resumed from its existing conversation.
  async function offerInterrupted() {
    try {
      const generation = accountGeneration;
      const [cut] = await invoke("chat_interrupted");
      if (!cut || turn || generation !== accountGeneration) return;
      await open(cut.conversation);
      if (generation !== accountGeneration || conversation !== cut.conversation) return;
      interruptedTask = cut;
      compose("devam et");
      render();
      toast("Yarım kalan çalışma hazır. Sürdürmek için mesajı gönder.");
    } catch { /* nothing was cut off, or it cannot be read: the app starts as usual */ }
  }
  window.addEventListener("wiqo-signed-in", refreshAccount);
  window.addEventListener("wiqo-signed-out", () => { accountGeneration++; syncAccount = null; syncHistoryKey = ""; latestSync = null; remoteTask = null; remoteAgent = null; interruptedTask = null; turn = null; task = null; messages = []; conversations = []; render(); renderList(); });
  refreshAccount();
  render(true);
  // The Ajanlar page opens a teammate's direct chat here: it is Wiqo's own chat, the server resolves the agent from the conversation id.
  // A recipe goes into the composer to be read and sent by the person, never sent for them (recipes.js).
  // A Mission from Keşfet goes in the same way, and its code rides with the message so the server treats the task as someone else's words.
  /** Puts words in the composer; `sendNow` sends them at once (a Mission run with "Çalıştır": someone else's still asks before every change). */
  function compose(text, mission = null, sendNow = false) {
    composedMission = mission;
    window.showSection("chat");
    input.value = text;
    autosize();
    input.focus();
    input.setSelectionRange(input.value.length, input.value.length);
    if (sendNow) $("chat-form").requestSubmit();
  }
  // `send` and `busy`: the voice conversation (talk.js) sends what was said as a spoken message of this chat and reads the answer aloud.
  window.WiqoChat = { open, compose, inGroup: () => isGroup(), userTurns: () => messages.filter((item) => item.role === "user").length,
    send: (text, options) => send(text, options?.spoken ? { spoken: true } : undefined), busy: () => turn !== null };
})();
