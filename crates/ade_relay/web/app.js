(function () {
  "use strict";

  const md = window.AdeMarkdown;
  const root = document.getElementById("app");
  const PAIRING_KEY = "ade.pairing";
  const PUSH_KEY = "ade.push";
  const REQUEST_TIMEOUT = 30000;

  const KIND_LABEL = { claude: "Claude Code", codex: "Codex", opencode: "OpenCode", antigravity: "Antigravity", minimax_code: "MiniMax Code" };
  const KIND_LETTER = { claude: "C", codex: "X", opencode: "O", antigravity: "A", minimax_code: "M" };
  const REASONING_LABEL = {
    minimal: "最低",
    low: "低",
    medium: "中",
    high: "高",
    xhigh: "超高",
    max: "最大",
    ultra: "Ultra",
    ultracode: "Ultracode",
    ultrathink: "Ultrathink",
  };
  const PERMISSION_LABEL = {
    ask: "每次询问",
    accept_edits: "自动接受编辑",
    auto: "自动",
    dont_ask: "不再询问",
    read_only: "只读",
    approve_for_me: "替我批准",
    full_access: "完全访问",
  };
  const TOOL_STATE = { running: "", completed: "✓", failed: "失败", canceled: "已取消" };

  // ---------------------------------------------------------------- helpers

  function h(tag, props, ...children) {
    const node = document.createElement(tag);
    if (props) {
      for (const [key, value] of Object.entries(props)) {
        if (value === undefined || value === null || value === false) continue;
        if (key === "class") node.className = value;
        else if (key === "text") node.textContent = value;
        else if (key === "html") node.innerHTML = value;
        else if (key === "on") for (const [event, handler] of Object.entries(value)) node.addEventListener(event, handler);
        else if (key === "style") node.style.cssText = value;
        else if (key in node && typeof value !== "string") node[key] = value;
        else node.setAttribute(key, value === true ? "" : value);
      }
    }
    for (const child of children.flat()) {
      if (child === undefined || child === null || child === false) continue;
      node.append(child instanceof Node ? child : document.createTextNode(String(child)));
    }
    return node;
  }

  function toast(text, onClick) {
    const node = h("div", { class: "toast", text });
    if (onClick) {
      node.addEventListener("click", () => {
        node.remove();
        onClick();
      });
    }
    document.body.append(node);
    setTimeout(() => node.remove(), onClick ? 6000 : 3500);
  }

  function errorText(error) {
    return error && error.message ? error.message : String(error);
  }

  function relativeTime(seconds) {
    if (!seconds) return "";
    const delta = Date.now() / 1000 - seconds;
    if (delta < 60) return "刚刚";
    if (delta < 3600) return `${Math.floor(delta / 60)} 分钟前`;
    if (delta < 86400) return `${Math.floor(delta / 3600)} 小时前`;
    if (delta < 86400 * 7) return `${Math.floor(delta / 86400)} 天前`;
    const date = new Date(seconds * 1000);
    return `${date.getMonth() + 1}月${date.getDate()}日`;
  }

  function basename(path) {
    if (!path) return "";
    const parts = String(path).split(/[\\/]/).filter(Boolean);
    return parts.length ? parts[parts.length - 1] : path;
  }

  function shortPath(path, base) {
    if (!path) return "";
    if (base && path.startsWith(base + "/")) return path.slice(base.length + 1);
    return path;
  }

  function brief(input) {
    if (input === undefined || input === null) return "";
    if (typeof input === "string") return input;
    for (const key of ["description", "command", "prompt", "query", "file_path", "path", "url", "pattern", "subject"]) {
      if (typeof input[key] === "string" && input[key].trim()) return input[key];
    }
    const text = JSON.stringify(input);
    return text.length > 160 ? text.slice(0, 160) + "…" : text;
  }

  function sameJson(left, right) {
    return JSON.stringify(left) === JSON.stringify(right);
  }

  // ---------------------------------------------------------------- speech

  const nativeSpeechSupported = "speechSynthesis" in window && typeof SpeechSynthesisUtterance !== "undefined";
  // Browsers without Web Speech (notably Android WebViews) play audio synthesized by Ade on the computer.
  const speechSupported = nativeSpeechSupported || typeof Audio !== "undefined";
  const SPEECH_MAX_CHARS = 80;
  const speechQueue = [];
  const speechAudioCache = new Map();
  let speechVoices = [];
  let speechActive = false;
  let speechUtterance = null;
  let speechAudioElement = null;
  let silentAudioCacheUrl = null;
  let speechGeneration = 0;
  let speechBlockedNotified = false;

  function refreshSpeechVoices() {
    if (!nativeSpeechSupported) return;
    try {
      speechVoices = window.speechSynthesis.getVoices() || [];
    } catch (error) {
      speechVoices = [];
    }
  }

  if (nativeSpeechSupported) {
    refreshSpeechVoices();
    if (typeof window.speechSynthesis.addEventListener === "function") {
      window.speechSynthesis.addEventListener("voiceschanged", refreshSpeechVoices);
    }
  }

  function silentAudioUrl() {
    if (silentAudioCacheUrl) return silentAudioCacheUrl;
    const buffer = new ArrayBuffer(46);
    const view = new DataView(buffer);
    const write = (offset, text) => {
      for (let index = 0; index < text.length; index += 1) {
        view.setUint8(offset + index, text.charCodeAt(index));
      }
    };
    write(0, "RIFF");
    view.setUint32(4, 38, true);
    write(8, "WAVE");
    write(12, "fmt ");
    view.setUint32(16, 16, true);
    view.setUint16(20, 1, true);
    view.setUint16(22, 1, true);
    view.setUint32(24, 8000, true);
    view.setUint32(28, 16000, true);
    view.setUint16(32, 2, true);
    view.setUint16(34, 16, true);
    write(36, "data");
    view.setUint32(40, 2, true);
    view.setInt16(44, 0, true);
    silentAudioCacheUrl = URL.createObjectURL(new Blob([buffer], { type: "audio/wav" }));
    return silentAudioCacheUrl;
  }

  let speechUnlocked = false;
  function unlockSpeech() {
    if (speechUnlocked || !speechSupported) return;
    speechUnlocked = true;
    if (nativeSpeechSupported) {
      refreshSpeechVoices();
      try {
        const utterance = new SpeechSynthesisUtterance("。");
        utterance.lang = "zh-CN";
        utterance.volume = 0;
        window.speechSynthesis.speak(utterance);
      } catch (error) {
        // On browsers that block synthesis before a gesture, this probe is best-effort.
      }
      return;
    }
    try {
      if (!speechAudioElement) speechAudioElement = new Audio();
      speechAudioElement.src = silentAudioUrl();
      const started = speechAudioElement.play();
      if (started && typeof started.then === "function") {
        started.then(
          () => {
            if (speechAudioElement) speechAudioElement.pause();
          },
          () => {},
        );
      }
    } catch (error) {
      // Reusing the same audio element keeps later playback allowed after this gesture.
    }
  }
  window.addEventListener("pointerdown", unlockSpeech, { once: true, capture: true });
  window.addEventListener("keydown", unlockSpeech, { once: true, capture: true });

  function pickSpeechVoice() {
    if (!speechVoices.length) refreshSpeechVoices();
    return (
      speechVoices.find((voice) => /^zh[-_]CN/i.test(voice.lang)) ||
      speechVoices.find((voice) => /^zh/i.test(voice.lang)) ||
      speechVoices.find((voice) => voice.default) ||
      null
    );
  }

  function markdownForSpeech(source) {
    let text = String(source || "");
    text = text.replace(/```[\s\S]*?```/g, " 代码块。 ");
    text = text.replace(/~~~[\s\S]*?~~~/g, " 代码块。 ");
    text = text.replace(/`([^`]+)`/g, "$1");
    text = text.replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1");
    text = text.replace(/\[([^\]]+)\]\([^)]*\)/g, "$1");
    text = text.replace(/<[^>]+>/g, " ");
    text = text.replace(/^\s{0,3}(?:#{1,6}|>)\s*/gm, "");
    text = text.replace(/^\s{0,3}(?:[-*+]|\d+\.)\s+/gm, "");
    text = text.replace(/^\s*\|?(?:\s*:?-+:?\s*\|)+\s*$/gm, " ");
    text = text.replace(/\|/g, " ");
    text = text.replace(/[*_~]{1,3}/g, "");
    text = text.replace(/^\s*(?:-{3,}|\*{3,})\s*$/gm, " ");
    return text.replace(/\s+/g, " ").trim();
  }

  function splitSpeechText(text) {
    const chunks = [];
    let rest = String(text || "").trim();
    while (rest.length > SPEECH_MAX_CHARS) {
      let cut = -1;
      for (const mark of ["。", "！", "？", "；", ".", "!", "?", ";", "，", ","]) {
        const index = rest.lastIndexOf(mark, SPEECH_MAX_CHARS);
        if (index >= SPEECH_MAX_CHARS * 0.4) {
          cut = index + 1;
          break;
        }
      }
      if (cut <= 0) {
        cut = rest.lastIndexOf(" ", SPEECH_MAX_CHARS);
        if (cut < SPEECH_MAX_CHARS * 0.4) cut = SPEECH_MAX_CHARS;
      }
      chunks.push(rest.slice(0, cut).trim());
      rest = rest.slice(cut).trim();
    }
    if (rest) chunks.push(rest);
    return chunks.filter(Boolean);
  }

  function stopSpeech() {
    speechQueue.length = 0;
    speechGeneration += 1;
    speechActive = false;
    speechUtterance = null;
    if (speechAudioElement) {
      speechAudioElement.onended = null;
      speechAudioElement.onerror = null;
      try {
        speechAudioElement.pause();
      } catch (error) {
        // Ignore a browser that rejects pausing an unloaded element.
      }
    }
    if (!nativeSpeechSupported) return;
    try {
      window.speechSynthesis.cancel();
    } catch (error) {
      // Speech is best-effort; some browsers reject cancel while idle.
    }
  }

  function finishSpeechAudio(generation, failure) {
    if (generation !== speechGeneration) return;
    speechActive = false;
    if (failure) {
      speechQueue.length = 0;
      if (!speechBlockedNotified) {
        speechBlockedNotified = true;
        toast(failure);
      }
      return;
    }
    pumpSpeech();
  }

  function playSpeechAudio(url, generation) {
    if (!speechAudioElement) speechAudioElement = new Audio();
    const audio = speechAudioElement;
    audio.onended = null;
    audio.onerror = null;
    try {
      audio.pause();
    } catch (error) {
      // Ignore a browser that rejects pausing before a source is attached.
    }
    audio.src = url;
    let done = false;
    const finish = (failure) => {
      if (done) return;
      done = true;
      finishSpeechAudio(generation, failure);
    };
    audio.onended = () => finish();
    audio.onerror = () => finish("语音音频播放失败");
    try {
      audio.currentTime = 0;
      const started = audio.play();
      if (started && typeof started.catch === "function") {
        started.catch((error) =>
          finish(
            error && error.name === "NotAllowedError"
              ? "请轻触页面后再试一次语音播报"
              : `语音播报失败：${errorText(error)}`,
          ),
        );
      }
    } catch (error) {
      finish(`语音播报失败：${errorText(error)}`);
    }
  }

  function pumpAudioSpeech(text) {
    const generation = speechGeneration;
    speechActive = true;
    const cached = speechAudioCache.get(text);
    if (cached) {
      playSpeechAudio(cached, generation);
      return;
    }
    request("speech", { text })
      .then((result) => {
        if (generation !== speechGeneration) return;
        if (!result || typeof result.data !== "string") throw new Error("没有返回语音数据");
        const binary = atob(result.data);
        const bytes = new Uint8Array(binary.length);
        for (let index = 0; index < binary.length; index += 1) bytes[index] = binary.charCodeAt(index);
        const blob = new Blob([bytes], { type: result.type || "audio/wav" });
        const url = URL.createObjectURL(blob);
        speechAudioCache.set(text, url);
        if (speechAudioCache.size > 48) {
          const oldest = speechAudioCache.keys().next().value;
          const oldUrl = speechAudioCache.get(oldest);
          speechAudioCache.delete(oldest);
          if (oldUrl !== url) URL.revokeObjectURL(oldUrl);
        }
        playSpeechAudio(url, generation);
      })
      .catch((error) => {
        if (generation !== speechGeneration) return;
        finishSpeechAudio(generation, `语音播报失败：${errorText(error)}`);
      });
  }

  function pumpSpeech() {
    if (!speechSupported || speechActive || !speechQueue.length) return;
    const text = speechQueue.shift();
    if (!nativeSpeechSupported) {
      pumpAudioSpeech(text);
      return;
    }
    const generation = speechGeneration;
    const utterance = new SpeechSynthesisUtterance(text);
    speechUtterance = utterance;
    utterance.lang = "zh-CN";
    utterance.rate = 1;
    const voice = pickSpeechVoice();
    if (voice) utterance.voice = voice;
    speechActive = true;
    const finish = () => {
      if (generation !== speechGeneration) return;
      speechUtterance = null;
      speechActive = false;
      pumpSpeech();
    };
    utterance.onend = finish;
    utterance.onerror = (event) => {
      if (generation !== speechGeneration) return;
      speechUtterance = null;
      speechActive = false;
      if (event && event.error === "not-allowed" && !speechBlockedNotified) {
        speechBlockedNotified = true;
        toast("语音播报被浏览器拦截，请先轻触页面");
      }
      pumpSpeech();
    };
    try {
      window.speechSynthesis.speak(utterance);
      if (window.speechSynthesis.paused) window.speechSynthesis.resume();
    } catch (error) {
      speechActive = false;
      speechQueue.length = 0;
    }
  }

  function speakText(text, interrupt) {
    if (!speechSupported) return false;
    const chunks = splitSpeechText(text);
    if (!chunks.length) return false;
    if (interrupt) stopSpeech();
    speechQueue.push(...chunks);
    pumpSpeech();
    return true;
  }

  function speakMarkdown(text, interrupt) {
    return speakText(markdownForSpeech(text), interrupt);
  }

  function speakPlain(text, interrupt) {
    return speakText(text, interrupt);
  }

  function sheet(build) {
    const overlay = h("div", { class: "overlay" });
    const panel = h("div", { class: "sheet" }, h("div", { class: "grip" }));
    const close = () => overlay.remove();
    overlay.addEventListener("click", (event) => {
      if (event.target === overlay) close();
    });
    overlay.append(panel);
    build(panel, close);
    document.body.append(overlay);
    return close;
  }

  function actionSheet(title, actions) {
    sheet((panel, close) => {
      if (title) panel.append(h("h3", { text: title }));
      for (const action of actions) {
        if (!action) continue;
        panel.append(
          h(
            "button",
            {
              class: `item${action.danger ? " danger" : ""}${action.selected ? " selected" : ""}`,
              on: {
                click: () => {
                  close();
                  action.run();
                },
              },
            },
            h("div", null, action.label, action.detail ? h("small", { text: action.detail }) : null),
          ),
        );
      }
    });
  }

  // ---------------------------------------------------------------- pairing

  function loadPairing() {
    const hash = new URLSearchParams(location.hash.slice(1));
    const device = hash.get("d");
    const secret = hash.get("k");
    if (device && secret) {
      const pairing = { device, secret };
      localStorage.setItem(PAIRING_KEY, JSON.stringify(pairing));
      history.replaceState(null, "", location.pathname + location.search);
      return pairing;
    }
    try {
      return JSON.parse(localStorage.getItem(PAIRING_KEY) || "null");
    } catch (error) {
      return null;
    }
  }

  const pairing = loadPairing();

  // ---------------------------------------------------------------- state

  const app = {
    status: "connecting",
    host: null,
    sessions: [],
    view: { name: "home", tab: "projects" },
    projects: null,
    showHidden: false,
    chats: new Map(),
    drafts: new Map(),
    images: new Map(),
    commands: new Map(),
    showArchived: false,
    filter: "all",
  };

  function chatKey(session, subagent) {
    return `${session}|${subagent || ""}`;
  }

  function chatData(session, subagent) {
    const key = chatKey(session, subagent);
    let chat = app.chats.get(key);
    if (!chat) {
      chat = {
        session,
        subagent,
        entries: [],
        state: null,
        open: new Set(),
        answers: new Map(),
        spoken: new Map(),
        speechTimer: null,
      };
      app.chats.set(key, chat);
    }
    return chat;
  }

  function draftFor(session) {
    let draft = app.drafts.get(session);
    if (!draft) {
      draft = { text: "", images: [], attachmentPaths: [], skills: [] };
      app.drafts.set(session, draft);
    }
    return draft;
  }

  function summary(session) {
    return app.sessions.find((item) => item.id === session);
  }

  function agentInfo(kind) {
    return app.host && app.host.agents ? app.host.agents.find((agent) => agent.kind === kind) : null;
  }

  // ---------------------------------------------------------------- connection

  let socket = null;
  let backoff = 1000;
  let reconnectTimer = null;
  let nextRequest = 1;
  const pending = new Map();

  function connect() {
    clearTimeout(reconnectTimer);
    if (socket) {
      socket.onclose = null;
      socket.close();
    }
    const url = `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/ws`;
    const ws = new WebSocket(url);
    socket = ws;
    if (app.status !== "hostOffline") setStatus("connecting");
    ws.onopen = () => {
      ws.send(JSON.stringify({ role: "client", device: pairing.device, secret: pairing.secret }));
    };
    ws.onmessage = (event) => {
      let message;
      try {
        message = JSON.parse(event.data);
      } catch (error) {
        return;
      }
      handleMessage(message);
    };
    ws.onclose = () => {
      if (socket !== ws) return;
      socket = null;
      failPending("连接已断开");
      if (app.status === "unauthorized") return;
      setStatus("disconnected");
      reconnectTimer = setTimeout(connect, backoff);
      backoff = Math.min(backoff * 2, 30000);
    };
  }

  function failPending(reason) {
    for (const [id, entry] of pending) {
      clearTimeout(entry.timer);
      entry.reject(new Error(reason));
      pending.delete(id);
    }
  }

  function request(method, params) {
    return new Promise((resolve, reject) => {
      if (!socket || socket.readyState !== WebSocket.OPEN || app.status !== "online") {
        reject(new Error(app.status === "hostOffline" ? "电脑上的 Ade 不在线" : "尚未连接"));
        return;
      }
      const id = nextRequest++;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error("请求超时"));
      }, REQUEST_TIMEOUT);
      pending.set(id, { resolve, reject, timer });
      socket.send(JSON.stringify({ id, method, params: params || {} }));
    });
  }

  function notify(method, params) {
    request(method, params).catch(() => {});
  }

  function setStatus(status) {
    app.status = status;
    renderStatus();
  }

  function handleMessage(message) {
    if (message.relay) {
      switch (message.relay) {
        case "hostOnline":
          backoff = 1000;
          setStatus("online");
          reopenView();
          break;
        case "hostOffline":
          failPending("电脑上的 Ade 已离线");
          setStatus("hostOffline");
          break;
        case "unauthorized":
          setStatus("unauthorized");
          break;
      }
      return;
    }
    if (message.id !== undefined && ("result" in message || "error" in message)) {
      const entry = pending.get(message.id);
      if (!entry) return;
      pending.delete(message.id);
      clearTimeout(entry.timer);
      if ("error" in message) entry.reject(new Error(message.error));
      else entry.resolve(message.result);
      return;
    }
    switch (message.event) {
      case "host":
        app.host = message;
        renderStatus();
        refreshPushSubscription();
        if (app.view.name === "home" || app.view.name === "project") loadProjects().catch(() => {});
        break;
      case "sessions":
        app.sessions = message.sessions || [];
        if (app.view.name === "home" || app.view.name === "project") renderPage();
        else if (app.view.name === "chat") renderChatHeader();
        break;
      case "state":
        applyState(message);
        break;
      case "entries":
        applyEntries(message);
        break;
      case "notify":
        onNotify(message);
        break;
    }
  }

  // Phones drop sockets in the background without telling the page.
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState !== "visible") {
      stopSpeech();
      return;
    }
    if (!pairing) return;
    if (!socket) {
      backoff = 1000;
      connect();
      return;
    }
    if (app.status === "online") {
      loadProjects().catch(() => {
        if (socket) socket.close();
      });
    }
  });

  // ---------------------------------------------------------------- routing

  function navigate(view, replace) {
    leaveView();
    app.view = view;
    const url = view.name === "chat" && !view.subagent ? `/?chat=${encodeURIComponent(view.session)}` : "/";
    if (replace) history.replaceState(view, "", url);
    else history.pushState(view, "", url);
    render();
  }

  function goBack() {
    if (history.state && history.length > 1 && app.view.name !== "home") history.back();
    else navigate({ name: "home", tab: "projects" }, true);
  }

  window.addEventListener("popstate", (event) => {
    leaveView();
    app.view = event.state && event.state.name ? event.state : { name: "home", tab: "projects" };
    render();
  });

  function leaveView() {
    const view = app.view;
    if (view.name === "chat") {
      stopSpeech();
      saveComposerDraft();
      notify("close", { session: view.session, subagent: view.subagent || null });
    }
  }

  function reopenView() {
    const view = app.view;
    if (view.name !== "chat") return;
    openViewRemotely(view);
  }

  // Ade answers with the whole transcript and state, replacing what is cached here.
  function openViewRemotely(view) {
    const opening = request("open", { session: view.session });
    const ready = view.subagent
      ? opening.then(() => request("openSubagent", { session: view.session, subagent: view.subagent }))
      : opening;
    ready.catch((error) => {
      toast(`打开对话失败：${errorText(error)}`);
    });
  }

  // ---------------------------------------------------------------- top level render

  let ui = {};

  function render() {
    root.replaceChildren();
    ui = {};
    if (!pairing) {
      root.append(
        h(
          "div",
          { class: "pair" },
          h("h1", { text: "尚未配对" }),
          h("p", { text: "在电脑上的 Ade 里打开“手机同步”，用手机扫描二维码或打开配对链接。" }),
        ),
      );
      return;
    }
    if (app.view.name === "chat") renderChat();
    else renderPage();
  }

  function statusText() {
    switch (app.status) {
      case "online":
        return null;
      case "connecting":
        return ["正在连接…", ""];
      case "disconnected":
        return ["与中继断开，正在重连…", ""];
      case "hostOffline":
        return ["电脑上的 Ade 不在线，等待它重新连接…", ""];
      case "unauthorized":
        return ["配对已失效。请在电脑上的 Ade 中重新扫描二维码。", "bad"];
      default:
        return null;
    }
  }

  function renderStatus() {
    if (ui.status) {
      const text = statusText();
      ui.status.replaceChildren();
      if (text) ui.status.append(h("div", { class: `banner ${text[1]}`, text: text[0] }));
    }
    if (ui.dot) {
      ui.dot.className = `dot ${app.status === "online" ? "online" : app.status === "unauthorized" ? "bad" : "warn"}`;
    }
  }

  // ---------------------------------------------------------------- home, projects and folders

  function topBar(options) {
    ui.dot = h("span", { class: "dot" });
    ui.title = h("b", { text: options.title || "" });
    return h(
      "header",
      { class: "bar" },
      options.back ? h("button", { class: "icon-button back", text: "‹", on: { click: goBack } }) : null,
      options.lead || h("div", { class: "title" }, ui.title),
      ui.dot,
      options.actions || [],
    );
  }

  function iconButton(text, title, onClick) {
    return h("button", { class: "icon-button", text, title, "aria-label": title, on: { click: onClick } });
  }

  // Keeps the scroll position when a page re-renders for live updates.
  function renderPage() {
    const view = app.view;
    const keepScroll = ui.list && ui.view === view ? ui.list.scrollTop : 0;
    root.replaceChildren();
    ui = { view };
    if (view.name === "project") renderProjectPage(view);
    else if (view.name === "browse") renderBrowsePage(view);
    else renderHome(view);
    if (ui.list) ui.list.scrollTop = keepScroll;
    renderStatus();
  }

  function renderHome(view) {
    const tab = view.tab === "chats" ? "chats" : "projects";
    const tabs = h(
      "div",
      { class: "segmented" },
      [
        ["projects", "项目"],
        ["chats", "对话"],
      ].map(([key, label]) =>
        h("button", {
          class: key === tab ? "on" : "",
          text: label,
          on: {
            click: () => {
              if (key === tab) return;
              app.view = { name: "home", tab: key };
              history.replaceState(app.view, "", "/");
              renderPage();
            },
          },
        }),
      ),
    );
    const bar = topBar({
      lead: h("div", { class: "title" }, tabs),
      actions: [
        tab === "projects"
          ? iconButton("📂", "打开文件夹", () => navigate({ name: "browse", path: app.host && app.host.home }))
          : iconButton("＋", "新建对话", () => newChatSheet(null)),
        iconButton("⋯", "更多", listMenu),
      ],
    });
    ui.status = h("div");
    ui.list = h("main", { class: "scroll" }, ui.status);
    if (tab === "projects") renderProjectList(ui.list);
    else renderChatList(ui.list, null);
    root.append(h("div", { class: "page" }, bar, ui.list));
  }

  function loadProjects() {
    return request("projects").then((projects) => {
      // Older Ade versions answer with bare paths.
      app.projects = (Array.isArray(projects) ? projects : []).map((project) =>
        typeof project === "string"
          ? { path: project, name: basename(project) || project, open: false, usedAt: 0 }
          : { ...project, name: project.name || basename(project.path) || project.path },
      );
      if (app.view.name === "home" || app.view.name === "project") renderPage();
      return projects;
    });
  }

  function projectCounts(path) {
    const sessions = app.sessions.filter((session) => session.projectRoot === path && !session.sideChat && !session.archived);
    return {
      total: sessions.length,
      working: sessions.filter((session) => session.working).length,
      waiting: sessions.filter((session) => session.needsInput).length,
      unseen: sessions.filter((session) => session.unseen && !session.needsInput).length,
    };
  }

  function homePath(path) {
    const home = app.host && app.host.home;
    if (home && (path === home || path.startsWith(home + "/"))) return "~" + path.slice(home.length);
    return path;
  }

  function renderProjectList(container) {
    if (!app.projects) {
      container.append(h("div", { class: "empty", text: app.status === "online" ? "加载中…" : "" }));
      if (app.status === "online") loadProjects().catch((error) => toast(`无法读取项目：${errorText(error)}`));
      return;
    }
    const known = new Set(app.projects.map((project) => project.path));
    const projects = app.projects.slice();
    // A chat can live in a folder Ade no longer lists as a project.
    for (const session of app.sessions) {
      if (session.projectRoot && !known.has(session.projectRoot)) {
        known.add(session.projectRoot);
        projects.push({ path: session.projectRoot, name: basename(session.projectRoot), open: false, usedAt: session.updatedAt });
      }
    }
    const open = projects.filter((project) => project.open);
    const recent = projects.filter((project) => !project.open);
    const section = (title, items) => {
      if (!items.length) return;
      container.append(h("div", { class: "group-title", text: title }));
      for (const project of items) container.append(projectRow(project));
    };
    section("电脑上已打开", open);
    section("最近", recent);
    if (!projects.length) container.append(h("div", { class: "empty", text: "还没有项目，点右上角 📂 打开一个文件夹" }));
    container.append(
      h(
        "button",
        { class: "row muted-row", on: { click: () => navigate({ name: "browse", path: app.host && app.host.home }) } },
        h("span", { class: "folder", text: "📂" }),
        h("div", { class: "body" }, h("div", { class: "name" }, h("span", { text: "打开其他文件夹…" }))),
      ),
    );
  }

  function projectRow(project) {
    const counts = projectCounts(project.path);
    const tail = [];
    if (counts.working) tail.push(h("span", { class: "count" }, h("span", { class: "spinner" }), String(counts.working)));
    if (counts.waiting) tail.push(h("span", { class: "badge input", text: `${counts.waiting} 待处理` }));
    else if (counts.unseen) tail.push(h("span", { class: "dot online" }));
    if (counts.total) tail.push(h("span", { class: "muted", text: String(counts.total) }));
    return h(
      "button",
      { class: "row", on: { click: () => navigate({ name: "project", path: project.path }) } },
      h("span", { class: `folder${project.open ? " open" : ""}`, text: String(project.name || "?").slice(0, 1).toUpperCase() }),
      h(
        "div",
        { class: "body" },
        h("div", { class: "name" }, h("span", { text: project.name })),
        h("div", { class: "meta" }, h("span", { text: homePath(project.path) })),
      ),
      tail,
    );
  }

  function renderChatList(container, projectPath) {
    const filters = h("div", { class: "filters" });
    for (const [key, label] of [
      ["all", "全部"],
      ["working", "运行中"],
      ["input", "待处理"],
      ["archived", "已归档"],
    ]) {
      filters.append(
        h("button", {
          class: `chip${app.filter === key ? " on" : ""}`,
          text: label,
          on: {
            click: () => {
              app.filter = key;
              renderPage();
            },
          },
        }),
      );
    }
    container.append(filters);
    const visible = app.sessions.filter((session) => {
      if (session.sideChat) return false;
      if (projectPath && session.projectRoot !== projectPath) return false;
      switch (app.filter) {
        case "working":
          return session.working && !session.archived;
        case "input":
          return (session.needsInput || session.unseen) && !session.archived;
        case "archived":
          return session.archived;
        default:
          return !session.archived;
      }
    });
    if (!visible.length) {
      container.append(h("div", { class: "empty", text: app.status === "online" ? "这里还没有对话" : "" }));
      return;
    }
    const byRecency = (left, right) => right.pinned - left.pinned || right.updatedAt - left.updatedAt;
    if (projectPath) {
      for (const session of visible.sort(byRecency)) container.append(sessionRow(session));
      return;
    }
    const groups = new Map();
    for (const session of visible) {
      const key = session.projectRoot || "";
      if (!groups.has(key)) groups.set(key, []);
      groups.get(key).push(session);
    }
    const ordered = [...groups.entries()].sort(
      (left, right) => Math.max(...right[1].map((s) => s.updatedAt)) - Math.max(...left[1].map((s) => s.updatedAt)),
    );
    for (const [project, sessions] of ordered) {
      container.append(
        h("button", {
          class: "group-title link",
          text: `${basename(project) || "其他"} ›`,
          on: { click: () => project && navigate({ name: "project", path: project }) },
        }),
      );
      for (const session of sessions.sort(byRecency)) container.append(sessionRow(session));
    }
  }

  function renderProjectPage(view) {
    const project = (app.projects || []).find((item) => item.path === view.path);
    const bar = topBar({
      back: true,
      title: basename(view.path) || view.path,
      actions: [
        iconButton("＋", "新建对话", () => newChatSheet(view.path)),
        iconButton("⋯", "更多", () => projectMenu(view.path, project)),
      ],
    });
    ui.status = h("div");
    ui.list = h("main", { class: "scroll" }, ui.status);
    ui.list.append(
      h(
        "div",
        { class: "project-line" },
        h("span", { class: "path", text: homePath(view.path) }),
        project && project.open
          ? h("span", { class: "muted", text: "电脑上已打开" })
          : h("button", { class: "link-button", text: "在电脑上打开", on: { click: () => openProject(view.path, false) } }),
      ),
    );
    renderChatList(ui.list, view.path);
    root.append(h("div", { class: "page" }, bar, ui.list));
    if (!app.projects && app.status === "online") loadProjects().catch(() => {});
  }

  function projectMenu(path, project) {
    actionSheet(basename(path), [
      project && project.open ? null : { label: "在电脑上打开", run: () => openProject(path, false) },
      { label: "复制路径", run: () => copyText(path) },
    ]);
  }

  function openProject(path, showProject) {
    toast("正在电脑上打开…");
    request("openProject", { path })
      .then(() => loadProjects())
      .then(() => {
        toast("已在电脑上打开");
        if (showProject) navigate({ name: "project", path }, true);
      })
      .catch((error) => toast(`打开失败：${errorText(error)}`));
  }

  function renderBrowsePage(view) {
    const bar = topBar({
      back: true,
      title: view.path ? basename(view.path) || "/" : "选择文件夹",
      actions: [iconButton("⋯", "更多", () => browseMenu(view))],
    });
    ui.status = h("div");
    ui.list = h("main", { class: "scroll" }, ui.status);
    const footer = h(
      "div",
      { class: "dock" },
      h("button", {
        class: "button primary wide",
        text: "在电脑上打开这个文件夹",
        disabled: !view.path,
        on: { click: () => view.path && openProject(view.path, true) },
      }),
    );
    root.append(h("div", { class: "page" }, bar, ui.list, footer));
    const body = h("div", null, h("div", { class: "empty", text: "加载中…" }));
    ui.list.append(body);
    if (app.status !== "online") return;
    request("listDirectory", { path: view.path || null, hidden: app.showHidden })
      .then((listing) => {
        if (app.view !== view) return;
        if (!view.path) {
          view.path = listing.path;
          history.replaceState(view, "", "/");
          ui.title.textContent = basename(listing.path) || "/";
          footer.firstChild.disabled = false;
        }
        body.replaceChildren(
          h("button", { class: "project-line path-button", text: listing.path, on: { click: () => typePath(view) } }),
        );
        if (listing.parent) {
          body.append(folderRow("..", "上一级", () => navigate({ name: "browse", path: listing.parent }, true)));
        }
        for (const entry of listing.entries) {
          body.append(folderRow(entry.name, null, () => navigate({ name: "browse", path: entry.path }, true)));
        }
        if (!listing.entries.length) body.append(h("div", { class: "empty", text: "没有子文件夹" }));
        if (listing.truncated) body.append(h("div", { class: "empty", text: "文件夹太多，只显示了一部分" }));
      })
      .catch((error) => body.replaceChildren(h("div", { class: "empty", text: errorText(error) })));
  }

  function folderRow(name, detail, onClick) {
    return h(
      "button",
      { class: "row compact", on: { click: onClick } },
      h("span", { class: "folder-icon", text: name === ".." ? "↰" : "📁" }),
      h("div", { class: "body" }, h("div", { class: "name" }, h("span", { text: detail || name }))),
    );
  }

  function typePath(view) {
    const next = prompt("输入文件夹路径", view.path || "");
    if (next && next.trim()) navigate({ name: "browse", path: next.trim() }, true);
  }

  function browseMenu(view) {
    actionSheet("文件夹", [
      {
        label: app.showHidden ? "不显示隐藏文件夹" : "显示隐藏文件夹",
        run: () => {
          app.showHidden = !app.showHidden;
          renderPage();
        },
      },
      { label: "输入路径", run: () => typePath(view) },
      app.host && app.host.home ? { label: "回到主目录", run: () => navigate({ name: "browse", path: app.host.home }, true) } : null,
      { label: "回到根目录", run: () => navigate({ name: "browse", path: "/" }, true) },
    ]);
  }

  function kindBadge(kind) {
    return h("span", { class: `kind ${kind}`, text: KIND_LETTER[kind] || "?" });
  }

  function sessionRow(session) {
    const tail = [];
    if (session.working) tail.push(h("span", { class: "spinner" }));
    if (session.needsInput) tail.push(h("span", { class: "badge input", text: "待输入" }));
    else if (session.outcome === "errored" && session.unseen) tail.push(h("span", { class: "badge error", text: "出错" }));
    else if (session.unseen) tail.push(h("span", { class: "dot online" }));
    const meta = [relativeTime(session.updatedAt)];
    if (session.branch) meta.push(session.branch);
    const row = h(
      "button",
      { class: "row", on: { click: () => navigate({ name: "chat", session: session.id }) } },
      kindBadge(session.kind),
      h(
        "div",
        { class: "body" },
        h("div", { class: "name" }, session.pinned ? "📌" : null, h("span", { text: session.title })),
        h("div", { class: "meta" }, meta.map((text) => h("span", { text }))),
      ),
      tail,
    );
    onLongPress(row, () => sessionMenu(session.id));
    return row;
  }

  function onLongPress(node, handler) {
    let timer = null;
    let fired = false;
    node.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      if (!fired) handler();
    });
    node.addEventListener("touchstart", () => {
      fired = false;
      timer = setTimeout(() => {
        fired = true;
        handler();
      }, 550);
    }, { passive: true });
    const cancel = () => clearTimeout(timer);
    node.addEventListener("touchend", (event) => {
      cancel();
      if (fired) event.preventDefault();
    });
    node.addEventListener("touchmove", cancel, { passive: true });
  }

  function listMenu() {
    const pushOn = localStorage.getItem(PUSH_KEY) === "on";
    actionSheet(app.host ? app.host.name : "Ade", [
      {
        label: pushOn ? "关闭通知" : "开启通知",
        detail: "对话完成或需要你处理时提醒",
        run: () => (pushOn ? disablePush() : enablePush()),
      },
      { label: "额度", detail: "查看订阅用量", run: usageSheet },
      {
        label: "取消配对",
        detail: "清除本机保存的配对信息",
        danger: true,
        run: () => {
          if (!confirm("确定取消配对吗？之后需要重新扫码。")) return;
          disablePush().finally(() => {
            localStorage.removeItem(PAIRING_KEY);
            location.replace("/");
          });
        },
      },
    ]);
  }

  function sessionMenu(id) {
    const session = summary(id);
    if (!session) return;
    actionSheet(session.title, [
      { label: "重命名", run: () => renameSession(id, session.title) },
      { label: session.pinned ? "取消置顶" : "置顶", run: () => runAction("pin", { session: id, value: !session.pinned }) },
      {
        label: session.archived ? "取消归档" : "归档",
        run: () => runAction("archive", { session: id, value: !session.archived }),
      },
      { label: "分叉对话", run: () => forkSession(id) },
      { label: "删除", danger: true, run: () => deleteSession(id) },
    ]);
  }

  function runAction(method, params) {
    return request(method, params).catch((error) => toast(`操作失败：${errorText(error)}`));
  }

  function renameSession(id, title) {
    const next = prompt("新的对话名称", title || "");
    if (next && next.trim()) runAction("rename", { session: id, title: next.trim() });
  }

  function forkSession(id) {
    request("fork", { session: id })
      .then((result) => navigate({ name: "chat", session: result.session }))
      .catch((error) => toast(`分叉失败：${errorText(error)}`));
  }

  function deleteSession(id) {
    if (!confirm("确定删除这个对话吗？此操作无法撤销。")) return;
    request("delete", { session: id })
      .then(() => {
        if (app.view.name === "chat" && app.view.session === id) navigate({ name: "home", tab: "projects" }, true);
      })
      .catch((error) => toast(`删除失败：${errorText(error)}`));
  }

  function newChatSheet(projectPath) {
    if (!app.host) {
      toast("尚未连接到电脑");
      return;
    }
    const agents = app.host.agents || [];
    const start = (kind, cwd) =>
      request("newChat", { kind, cwd })
        .then((result) => navigate({ name: "chat", session: result.session }))
        .catch((error) => toast(`新建失败：${errorText(error)}`));
    const pickProject = (kind) => {
      if (projectPath) {
        start(kind, projectPath);
        return;
      }
      const projects = app.projects || [];
      if (!projects.length) {
        toast("还没有项目，先在“项目”里打开一个文件夹");
        return;
      }
      actionSheet(
        `新建 ${KIND_LABEL[kind] || kind} 对话`,
        projects.map((project) => ({
          label: project.name,
          detail: homePath(project.path),
          run: () => start(kind, project.path),
        })),
      );
    };
    const choose = () => {
      if (agents.length === 1) pickProject(agents[0].kind);
      else actionSheet("选择智能体", agents.map((agent) => ({ label: agent.label, run: () => pickProject(agent.kind) })));
    };
    if (!projectPath && !app.projects) loadProjects().then(choose, (error) => toast(`无法读取项目：${errorText(error)}`));
    else choose();
  }

  async function usageSheet() {
    const agents = (app.host && app.host.agents ? app.host.agents : []).filter((agent) => agent.hasUsage);
    if (!agents.length) {
      toast("没有可查看额度的智能体");
      return;
    }
    let body = null;
    sheet((panel) => {
      panel.append(h("h3", { text: "额度" }));
      body = h("div", null, h("div", { class: "empty", text: "加载中…" }));
      panel.append(body);
    });
    const load = async (retry) => {
      const results = await Promise.all(
        agents.map((agent) =>
          request("usage", { kind: agent.kind })
            .then((result) => ({ agent, result }))
            .catch((error) => ({ agent, error })),
        ),
      );
      body.replaceChildren();
      let loading = false;
      for (const { agent, result, error } of results) {
        const block = h("div", { class: "usage" }, h("b", { text: agent.label }));
        if (error) block.append(h("small", { text: ` ${errorText(error)}` }));
        else if (result.usage) {
          if (result.usage.planLabel) block.append(h("small", { text: ` · ${result.usage.planLabel}` }));
          for (const window of result.usage.windows || []) {
            const fraction = Math.max(0, Math.min(1, window.usedFraction || 0));
            const resets = window.resetsAt ? `，${new Date(window.resetsAt).toLocaleString("zh-CN", { hour12: false })} 重置` : "";
            block.append(
              h("div", { class: "meter" }, h("div", { style: `width:${(fraction * 100).toFixed(1)}%` })),
              h("small", { text: `${window.label}：已用 ${(fraction * 100).toFixed(0)}%${resets}` }),
            );
          }
        } else {
          if (result.loading) loading = true;
          block.append(h("small", { text: result.loading ? " 加载中…" : result.error ? ` ${result.error}` : " 暂无数据" }));
        }
        body.append(block);
      }
      if (loading && retry < 5) setTimeout(() => load(retry + 1), 1500);
    };
    load(0);
  }

  // ---------------------------------------------------------------- chat

  function renderChat() {
    const view = app.view;
    if (view.name !== "chat") return;
    const chat = chatData(view.session, view.subagent);
    root.replaceChildren();
    ui = { chat, view };
    ui.headerSpinner = h("span", { class: "spinner", style: "display:none" });
    const bar = topBar({
      back: true,
      actions: [ui.headerSpinner, view.subagent ? null : iconButton("⋯", "更多", chatMenu)],
    });
    ui.status = h("div");
    ui.entries = h("div", { class: "entries" });
    ui.working = h("div", { class: "working" });
    ui.scroll = h("main", { class: "scroll" }, ui.status, ui.entries, ui.working);
    const page = h("div", { class: "page" }, bar, ui.scroll);
    if (!view.subagent) {
      ui.dock = h("section", { class: "dock" });
      buildDock(chat);
      page.append(ui.dock);
    }
    root.append(page);
    renderStatus();
    renderChatHeader();
    renderEntriesFrom(chat, 0);
    renderChatState(chat);
    scrollToBottom();
    if (app.status === "online") openViewRemotely(view);
  }

  function isCurrent(chat) {
    return (
      app.view.name === "chat" &&
      ui.chat === chat &&
      app.view.session === chat.session &&
      (app.view.subagent || null) === (chat.subagent || null)
    );
  }

  function renderChatHeader() {
    if (app.view.name !== "chat" || !ui.title) return;
    const view = app.view;
    const main = chatData(view.session, null);
    const listed = summary(view.session);
    const state = main.state;
    if (view.subagent) {
      const tool = main.entries.find((entry) => entry.type === "tool" && entry.id === view.subagent);
      ui.title.textContent = tool ? `子代理 · ${brief(tool.call.input) || tool.call.name || ""}` : "子代理";
      return;
    }
    ui.title.textContent = (state && state.title) || (listed && listed.title) || "对话";
  }

  function speechAllowedInChat(chat) {
    return (
      speechSupported &&
      document.visibilityState === "visible" &&
      isCurrent(chat) &&
      !(chat.state && chat.state.deleted)
    );
  }

  function resetSpokenBaseline(chat) {
    chat.spoken = new Map();
    const working = !!(chat.state && chat.state.working);
    chat.entries.forEach((entry, index) => {
      if (entry.type !== "assistant") return;
      const streaming = working && index === chat.entries.length - 1;
      if (!streaming) chat.spoken.set(index, entry.text || "");
    });
  }

  function scheduleSpeechCheck(chat) {
    if (!speechSupported) return;
    if (chat.speechTimer) clearTimeout(chat.speechTimer);
    chat.speechTimer = setTimeout(() => {
      chat.speechTimer = null;
      checkAssistantSpeech(chat);
    }, 120);
  }

  function checkAssistantSpeech(chat) {
    if (!chat.entries.length) return;
    const working = !!(chat.state && chat.state.working);
    for (let index = 0; index < chat.entries.length; index += 1) {
      const entry = chat.entries[index];
      if (entry.type !== "assistant") continue;
      const finalized = index < chat.entries.length - 1 || !working;
      if (!finalized) continue;
      const text = entry.text || "";
      if (chat.spoken.get(index) === text) continue;
      chat.spoken.set(index, text);
      if (!speechAllowedInChat(chat)) continue;
      speakMarkdown(text, false);
    }
  }

  function applyEntries(message) {
    const chat = chatData(message.session, message.subagent);
    const from = Math.min(message.from, chat.entries.length);
    chat.entries.length = from;
    chat.entries.push(...message.entries);
    if (from === 0) resetSpokenBaseline(chat);
    else scheduleSpeechCheck(chat);
    if (isCurrent(chat)) {
      const follow = nearBottom();
      renderEntriesFrom(chat, from);
      if (follow) scrollToBottom();
    }
    if (!message.subagent && app.view.name === "chat" && app.view.subagent && app.view.session === message.session) {
      renderChatHeader();
    }
  }

  function applyState(message) {
    const chat = chatData(message.session, message.subagent);
    const previous = chat.state;
    chat.state = message.state;
    scheduleSpeechCheck(chat);
    if (!message.subagent && message.state.deleted && app.view.name === "chat" && app.view.session === message.session) {
      toast("这个对话已被删除");
      navigate({ name: "home", tab: "projects" }, true);
      return;
    }
    if (isCurrent(chat)) {
      const follow = nearBottom();
      if (!message.subagent && previous && !sameJson(previous.editable, message.state.editable)) {
        rerenderUserEntries(chat);
      }
      if (!message.subagent && previous && !sameJson(previous.subagents, message.state.subagents)) {
        rerenderToolEntries(chat);
      }
      renderChatHeader();
      renderChatState(chat);
      if (follow) scrollToBottom();
    } else if (!message.subagent && app.view.name === "chat" && app.view.subagent && app.view.session === message.session) {
      renderChatHeader();
    }
  }

  function nearBottom() {
    if (!ui.scroll) return false;
    return ui.scroll.scrollHeight - ui.scroll.scrollTop - ui.scroll.clientHeight < 120;
  }

  function scrollToBottom() {
    if (!ui.scroll) return;
    requestAnimationFrame(() => {
      if (ui.scroll) ui.scroll.scrollTop = ui.scroll.scrollHeight;
    });
  }

  function renderEntriesFrom(chat, from) {
    const list = ui.entries;
    if (!list) return;
    while (list.children.length > from) list.lastChild.remove();
    for (let index = list.children.length; index < chat.entries.length; index += 1) {
      list.append(renderEntry(chat, chat.entries[index], index));
    }
  }

  function rerenderUserEntries(chat) {
    chat.entries.forEach((entry, index) => {
      const node = ui.entries.children[index];
      if (entry.type === "user" && node) node.replaceWith(renderEntry(chat, entry, index));
    });
  }

  function rerenderToolEntries(chat) {
    chat.entries.forEach((entry, index) => {
      const node = ui.entries.children[index];
      if (entry.type === "tool" && node) node.replaceWith(renderEntry(chat, entry, index));
    });
  }

  function renderEntry(chat, entry, index) {
    switch (entry.type) {
      case "user":
        return renderUser(chat, entry, index);
      case "assistant":
        return renderAssistant(entry);
      case "thinking":
        return renderThinking(chat, entry, index);
      case "tool":
        return renderTool(chat, entry);
      case "notice":
        return h("div", { class: `notice${entry.is_error ? " error" : ""}`, text: entry.text });
      case "image": {
        const image = h("img", { alt: "" });
        loadImage(chat.session, entry.path, image);
        image.addEventListener("click", () => viewImage(image.src));
        return h("div", { class: "entry image" }, image);
      }
      default:
        return h("div");
    }
  }

  function renderAssistant(entry) {
    const node = h("div", { class: "entry assistant" });
    node.append(h("div", { class: "markdown", html: md.render(entry.text) }));
    if (markdownForSpeech(entry.text)) {
      node.append(
        h(
          "div",
          { class: "actions" },
          h("button", {
            text: "🔊 再读一遍",
            on: {
              click: () => {
                if (!speechSupported) {
                  toast("当前浏览器不支持语音播报");
                  return;
                }
                speechBlockedNotified = false;
                speakMarkdown(entry.text, true);
              },
            },
          }),
        ),
      );
    }
    return node;
  }

  function renderUser(chat, entry, index) {
    const node = h("div", { class: "entry user" });
    if (entry.attachments && entry.attachments.length) {
      const thumbs = h("div", { class: "thumbs" });
      for (const path of entry.attachments) {
        const image = h("img", { class: "thumb", alt: "" });
        loadImage(chat.session, path, image);
        image.addEventListener("click", () => viewImage(image.src));
        thumbs.append(image);
      }
      node.append(thumbs);
    }
    if (entry.text) node.append(h("div", { class: "bubble", text: entry.text }));
    if (entry.undelivered) node.append(h("div", { class: "undelivered", text: "未送达" }));
    const actions = h("div", { class: "actions" });
    actions.append(
      h("button", {
        text: "复制",
        on: { click: () => copyText(entry.text) },
      }),
    );
    if (!chat.subagent && chat.state && (chat.state.editable || []).includes(index)) {
      actions.append(h("button", { text: "编辑", on: { click: () => editMessage(chat, index) } }));
    }
    node.append(actions);
    return node;
  }

  function copyText(text) {
    if (navigator.clipboard && window.isSecureContext) {
      navigator.clipboard.writeText(text).then(
        () => toast("已复制"),
        () => toast("复制失败"),
      );
    } else {
      toast("当前浏览器不支持复制");
    }
  }

  function fold(chat, key, head, buildContent, extraClass) {
    const node = h("div", { class: `fold ${extraClass || ""}` });
    const content = h("div", { class: "content" });
    const toggle = () => {
      if (chat.open.has(key)) {
        chat.open.delete(key);
        content.replaceChildren();
        content.remove();
      } else {
        chat.open.add(key);
        buildContent(content);
        node.append(content);
      }
    };
    node.append(h("button", { class: "head", on: { click: toggle } }, head));
    if (chat.open.has(key)) {
      buildContent(content);
      node.append(content);
    }
    return node;
  }

  function renderThinking(chat, entry, index) {
    const preview = (entry.text || "").trim().split("\n")[0];
    return fold(
      chat,
      `thinking:${index}`,
      [h("span", { class: "label", text: "思考" }), h("span", { class: "detail", text: preview })],
      (content) => content.append(h("div", { class: "markdown", html: md.render(entry.text) })),
      "thinking",
    );
  }

  function toolSummary(call, cwd) {
    switch (call.kind) {
      case "exec":
        return ["终端", call.command];
      case "readFile":
        return ["读取", shortPath(call.path, cwd)];
      case "writeFile":
        return ["写入", shortPath(call.path, cwd)];
      case "editFile":
        return ["编辑", shortPath(call.path, cwd)];
      case "applyPatch":
        return ["补丁", shortPath(call.path || "", cwd)];
      case "search":
        return ["搜索", call.path ? `${call.pattern} · ${shortPath(call.path, cwd)}` : call.pattern];
      case "glob":
        return ["查找文件", call.pattern];
      case "webFetch":
        return ["抓取网页", call.url];
      case "webSearch":
        return ["网页搜索", call.query];
      case "todo": {
        const items = call.items || [];
        return ["待办", `${items.filter((item) => item.done).length}/${items.length}`];
      }
      case "mcp":
        return [`${call.server} · ${call.tool}`, brief(call.input)];
      default:
        if (call.name === "Agent" || String(call.name || "").startsWith("Agent: ")) return ["子代理", brief(call.input)];
        return [call.name || "工具", brief(call.input)];
    }
  }

  function renderTool(chat, entry) {
    const main = chatData(chat.session, null);
    const cwd = main.state ? main.state.cwd : "";
    const [label, detail] = toolSummary(entry.call || {}, cwd);
    const stateNode =
      entry.status === "running"
        ? h("span", { class: "spinner" })
        : h("span", { class: `state ${entry.status}`, text: TOOL_STATE[entry.status] || "" });
    const subagent =
      !chat.subagent && main.state && (main.state.subagents || []).find((item) => item.id === entry.id);
    const head = [h("span", { class: "label", text: label }), h("span", { class: "detail", text: detail || "" }), stateNode];
    const node = fold(chat, `tool:${entry.id}`, head, (content) => {
      if (subagent) {
        content.append(
          h("button", {
            class: "link-button",
            text: "查看子代理的过程 ›",
            on: { click: () => navigate({ name: "chat", session: chat.session, subagent: entry.id }) },
          }),
        );
      }
      const call = entry.call || {};
      if (call.kind === "exec" && call.command) content.append(h("pre", { class: "output", text: `$ ${call.command}` }));
      if (call.kind === "todo") {
        for (const item of call.items || []) {
          const status = item.done ? "☑" : item.status === "inProgress" ? "◐" : "☐";
          content.append(h("div", { class: `todo-item${item.done ? " done" : ""}`, text: `${status} ${item.text}` }));
        }
      }
      const diff =
        entry.diff ||
        (call.kind === "writeFile" && typeof call.content === "string"
          ? { path: call.path, oldText: null, newText: call.content }
          : call.kind === "editFile" && typeof call.new_string === "string"
            ? { path: call.path, oldText: call.old_string || "", newText: call.new_string }
            : null);
      if (diff) content.append(renderDiff(diff, cwd));
      if (entry.output) content.append(h("pre", { class: "output", text: entry.output }));
      if (!content.children.length) content.append(h("div", { class: "notice", text: "没有输出" }));
    });
    return node;
  }

  // Line diff of the edited region, trimmed to the changed lines with a little context.
  function lineDiff(oldLines, newLines) {
    let start = 0;
    while (start < oldLines.length && start < newLines.length && oldLines[start] === newLines[start]) start += 1;
    let oldEnd = oldLines.length;
    let newEnd = newLines.length;
    while (oldEnd > start && newEnd > start && oldLines[oldEnd - 1] === newLines[newEnd - 1]) {
      oldEnd -= 1;
      newEnd -= 1;
    }
    const ops = [];
    for (let index = 0; index < start; index += 1) ops.push([" ", oldLines[index]]);
    const a = oldLines.slice(start, oldEnd);
    const b = newLines.slice(start, newEnd);
    if (a.length * b.length > 4000000) {
      for (const line of a) ops.push(["-", line]);
      for (const line of b) ops.push(["+", line]);
    } else {
      const width = b.length + 1;
      const table = new Uint32Array((a.length + 1) * width);
      for (let i = a.length - 1; i >= 0; i -= 1) {
        for (let j = b.length - 1; j >= 0; j -= 1) {
          table[i * width + j] =
            a[i] === b[j] ? table[(i + 1) * width + j + 1] + 1 : Math.max(table[(i + 1) * width + j], table[i * width + j + 1]);
        }
      }
      let i = 0;
      let j = 0;
      while (i < a.length || j < b.length) {
        if (i < a.length && j < b.length && a[i] === b[j]) {
          ops.push([" ", a[i]]);
          i += 1;
          j += 1;
        } else if (j < b.length && (i >= a.length || table[i * width + j + 1] >= table[(i + 1) * width + j])) {
          ops.push(["+", b[j]]);
          j += 1;
        } else {
          ops.push(["-", a[i]]);
          i += 1;
        }
      }
    }
    for (let index = oldEnd; index < oldLines.length; index += 1) ops.push([" ", oldLines[index]]);
    return ops;
  }

  function renderDiff(diff, cwd) {
    const oldText = diff.oldText === undefined || diff.oldText === null ? null : diff.oldText;
    const lines = h("div", { class: "lines" });
    if (oldText === null) {
      for (const line of (diff.newText || "").split("\n")) lines.append(h("div", { class: "line add", text: `+ ${line}` }));
    } else {
      const ops = lineDiff(oldText.split("\n"), (diff.newText || "").split("\n"));
      const changed = ops.map((op) => op[0] !== " ");
      const context = 3;
      const show = ops.map((_, index) => {
        for (let offset = -context; offset <= context; offset += 1) if (changed[index + offset]) return true;
        return false;
      });
      let skipped = false;
      ops.forEach(([kind, text], index) => {
        if (!show[index]) {
          if (!skipped) lines.append(h("div", { class: "line gap", text: "⋯" }));
          skipped = true;
          return;
        }
        skipped = false;
        const cls = kind === "+" ? "add" : kind === "-" ? "del" : "";
        lines.append(h("div", { class: `line ${cls}`, text: `${kind} ${text}` }));
      });
    }
    return h(
      "div",
      { class: "diff" },
      h("div", { class: "path", text: `${shortPath(diff.path, cwd)}${oldText === null ? "（新文件）" : ""}` }),
      lines,
    );
  }

  function loadImage(session, path, image) {
    const key = `${session}|${path}`;
    let loading = app.images.get(key);
    if (!loading) {
      loading = request("image", { session, path }).then((result) => `data:${result.type};base64,${result.data}`);
      app.images.set(key, loading);
      loading.catch(() => app.images.delete(key));
    }
    loading.then(
      (url) => {
        image.src = url;
      },
      () => {
        image.alt = "图片无法加载";
      },
    );
  }

  function viewImage(src) {
    if (!src) return;
    const viewer = h("div", { class: "viewer", on: { click: () => viewer.remove() } }, h("img", { src }));
    document.body.append(viewer);
  }

  // ---------------------------------------------------------------- dock: questions, queue, composer

  function buildDock(chat) {
    const draft = draftFor(chat.session);
    ui.questions = h("div");
    ui.queue = h("div");
    ui.suggestions = h("div");
    ui.pendingImages = h("div", { class: "pending-images" });
    ui.textarea = h("textarea", { rows: 1, placeholder: "给智能体发消息…" });
    ui.textarea.value = draft.text;
    ui.textarea.addEventListener("input", () => {
      autosize();
      draftFor(chat.session).text = ui.textarea.value;
      updateSendButton();
      updateSuggestions(chat);
    });
    ui.fileInput = h("input", { type: "file", accept: "image/*", multiple: true, style: "display:none" });
    ui.fileInput.addEventListener("change", () => addImages(chat, ui.fileInput.files));
    ui.attach = h("button", { class: "icon-button", text: "＋", title: "添加图片", on: { click: () => ui.fileInput.click() } });
    ui.stop = h("button", { class: "icon-button stop", text: "■", title: "停止", on: { click: () => stopChat(chat) } });
    ui.send = h("button", { class: "icon-button send", text: "↑", title: "发送", on: { click: () => sendMessage(chat) } });
    ui.statusLine = h("div", { class: "status-line" });
    ui.dock.append(
      ui.questions,
      ui.queue,
      ui.suggestions,
      ui.pendingImages,
      h("div", { class: "composer" }, ui.attach, ui.fileInput, ui.textarea, ui.stop, ui.send),
      ui.statusLine,
    );
    renderPendingImages(chat);
    requestAnimationFrame(autosize);
    updateSendButton();
  }

  function saveComposerDraft() {
    if (ui.textarea && ui.chat) draftFor(ui.chat.session).text = ui.textarea.value;
  }

  function autosize() {
    if (!ui.textarea) return;
    ui.textarea.style.height = "auto";
    ui.textarea.style.height = `${Math.min(ui.textarea.scrollHeight, window.innerHeight * 0.4)}px`;
  }

  function updateSendButton() {
    if (!ui.send || !ui.chat) return;
    const draft = draftFor(ui.chat.session);
    const empty = !ui.textarea.value.trim() && !draft.images.length && !draft.attachmentPaths.length;
    ui.send.disabled = empty || ui.sending;
  }

  function renderChatState(chat) {
    const state = chat.state;
    if (ui.working) {
      ui.working.replaceChildren();
      const working = chat.subagent ? state && state.running : state && state.working;
      if (working) {
        ui.working.append(h("span", { class: "spinner" }), state.compacting ? "正在压缩上下文…" : "正在工作…");
      } else if (chat.subagent && state && state.missing) {
        ui.working.append("子代理的记录已不在电脑上");
      }
    }
    if (ui.headerSpinner) {
      const working = chat.subagent ? state && state.running : state && state.working;
      ui.headerSpinner.style.display = working ? "" : "none";
    }
    if (chat.subagent || !ui.dock) return;
    if (ui.stop) ui.stop.style.display = state && state.working ? "" : "none";
    renderQuestions(chat);
    renderQueue(chat);
    renderStatusLine(chat);
  }

  function renderQuestions(chat) {
    const questions = (chat.state && chat.state.questions) || [];
    const signature = JSON.stringify(questions);
    if (ui.questionsSignature === signature) return;
    ui.questionsSignature = signature;
    ui.questions.replaceChildren();
    for (const pending of questions) {
      ui.questions.append(pending.permission ? permissionCard(chat, pending) : questionCard(chat, pending));
    }
  }

  function permissionCard(chat, pending) {
    const card = h("div", { class: "card" }, h("h4", { text: "需要你的许可" }));
    for (const question of pending.questions) card.append(h("div", { class: "question-text", text: question.question }));
    const answer = (allow) =>
      request("permission", { session: chat.session, question: pending.id, allow }).catch((error) =>
        toast(`回复失败：${errorText(error)}`),
      );
    card.append(
      h(
        "div",
        { class: "buttons" },
        h("button", { class: "button danger", text: "拒绝", on: { click: () => answer(false) } }),
        h("button", { class: "button primary", text: "允许", on: { click: () => answer(true) } }),
      ),
    );
    return card;
  }

  function questionCard(chat, pending) {
    const card = h("div", { class: "card" });
    const fields = [];
    for (const question of pending.questions) {
      let answer = chat.answers.get(question.id);
      if (!answer) {
        answer = { labels: new Set(), text: question.prefill || "" };
        chat.answers.set(question.id, answer);
      }
      if (question.header) card.append(h("h4", { text: question.header }));
      card.append(h("div", { class: "question-text", text: question.question }));
      if (question.options && question.options.length) {
        const options = h("div", { class: "options" });
        const paint = () => {
          [...options.children].forEach((button) => button.classList.toggle("on", answer.labels.has(button.dataset.label)));
        };
        for (const option of question.options) {
          const button = h("button", {
            class: "option",
            text: option,
            on: {
              click: () => {
                if (question.multiSelect) {
                  if (answer.labels.has(option)) answer.labels.delete(option);
                  else answer.labels.add(option);
                } else {
                  answer.labels = new Set(answer.labels.has(option) ? [] : [option]);
                }
                paint();
              },
            },
          });
          button.dataset.label = option;
          options.append(button);
        }
        card.append(options);
        paint();
      }
      if (question.acceptsTypedAnswer || !question.options || !question.options.length) {
        const input = question.multiline
          ? h("textarea", { class: "answer", rows: 3, placeholder: "输入回答…" })
          : h("input", { class: "answer", placeholder: question.options && question.options.length ? "或者输入其他回答…" : "输入回答…" });
        input.value = answer.text;
        input.style.cssText = "padding:8px 10px;border-radius:10px;border:1px solid var(--line);background:var(--panel-2);";
        input.addEventListener("input", () => {
          answer.text = input.value;
        });
        card.append(input);
      }
      fields.push([question, answer]);
    }
    const submit = h("button", {
      class: "button primary",
      text: "提交回答",
      on: {
        click: () => {
          const answers = fields.map(([question, answer]) => {
            const labels = [...answer.labels];
            const typed = answer.text.trim();
            if (typed && (!labels.length || question.multiSelect)) labels.push(typed);
            return { questionId: question.id, labels };
          });
          submit.disabled = true;
          request("answer", { session: chat.session, question: pending.id, answers })
            .then(() => fields.forEach(([question]) => chat.answers.delete(question.id)))
            .catch((error) => {
              submit.disabled = false;
              toast(`回答失败：${errorText(error)}`);
            });
        },
      },
    });
    card.append(h("div", { class: "buttons" }, submit));
    return card;
  }

  function renderQueue(chat) {
    const queue = (chat.state && chat.state.queue) || [];
    const signature = JSON.stringify(queue);
    if (ui.queueSignature === signature) return;
    ui.queueSignature = signature;
    ui.queue.replaceChildren();
    if (!queue.length) return;
    const card = h("div", { class: "card" }, h("h4", { text: `排队中的消息（${queue.length}）` }));
    for (const queued of queue) {
      const act = (action) =>
        request("queue", { session: chat.session, queued: queued.id, action }).catch((error) =>
          toast(`操作失败：${errorText(error)}`),
        );
      card.append(
        h(
          "div",
          { class: "queued" },
          h("span", {
            class: "text",
            text: (queued.attachments && queued.attachments.length ? `🖼×${queued.attachments.length} ` : "") + queued.text,
          }),
          h("button", { text: "插入当前回合", on: { click: () => act("steer") } }),
          h("button", { text: "立即发送", on: { click: () => act("sendNow") } }),
          h("button", { text: "删除", on: { click: () => act("remove") } }),
        ),
      );
    }
    ui.queue.append(card);
  }

  function renderStatusLine(chat) {
    const state = chat.state;
    ui.statusLine.replaceChildren();
    if (!state) return;
    const settings = state.settings || {};
    ui.statusLine.append(
      h("button", {
        text: [KIND_LABEL[state.kind] || state.kind, basename(state.projectRoot), state.branch].filter(Boolean).join(" · "),
        on: { click: () => state.projectRoot && navigate({ name: "project", path: state.projectRoot }) },
      }),
    );
    const parts = [
      settings.model || "默认模型",
      settings.reasoning ? `推理 ${REASONING_LABEL[settings.reasoning] || settings.reasoning}` : null,
      PERMISSION_LABEL[settings.permission] || settings.permission,
    ].filter(Boolean);
    ui.statusLine.append(h("button", { text: `${parts.join(" · ")} ▾`, on: { click: () => settingsSheet(chat) } }));
    const context = state.context;
    if (context && context.tokens && context.window) {
      ui.statusLine.append(h("span", { text: `上下文 ${Math.round((context.tokens / context.window) * 100)}%` }));
    }
    const tasks = state.backgroundTasks || [];
    if (tasks.length) {
      ui.statusLine.append(h("button", { text: `后台任务 ${tasks.length}`, on: { click: () => tasksSheet(chat) } }));
    }
  }

  async function addImages(chat, files) {
    const draft = draftFor(chat.session);
    for (const file of [...files]) {
      try {
        draft.images.push(await prepareImage(file));
      } catch (error) {
        toast(`无法读取图片：${errorText(error)}`);
      }
    }
    ui.fileInput.value = "";
    renderPendingImages(chat);
    updateSendButton();
  }

  // Large photos are scaled down on the phone so the upload stays small.
  function prepareImage(file) {
    return new Promise((resolve, reject) => {
      const url = URL.createObjectURL(file);
      const image = new Image();
      image.onload = () => {
        URL.revokeObjectURL(url);
        const keepOriginal =
          ["image/png", "image/jpeg", "image/gif", "image/webp"].includes(file.type) &&
          file.size < 1500000 &&
          Math.max(image.width, image.height) <= 2048;
        if (keepOriginal) {
          readAsBase64(file).then((data) => resolve({ type: file.type, data, preview: `data:${file.type};base64,${data}` }), reject);
          return;
        }
        const scale = Math.min(1, 2048 / Math.max(image.width, image.height));
        const canvas = document.createElement("canvas");
        canvas.width = Math.round(image.width * scale);
        canvas.height = Math.round(image.height * scale);
        canvas.getContext("2d").drawImage(image, 0, 0, canvas.width, canvas.height);
        const dataUrl = canvas.toDataURL("image/jpeg", 0.85);
        resolve({ type: "image/jpeg", data: dataUrl.split(",")[1], preview: dataUrl });
      };
      image.onerror = () => {
        URL.revokeObjectURL(url);
        reject(new Error("不支持的图片格式"));
      };
      image.src = url;
    });
  }

  function readAsBase64(file) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(String(reader.result).split(",")[1]);
      reader.onerror = () => reject(reader.error);
      reader.readAsDataURL(file);
    });
  }

  function renderPendingImages(chat) {
    const draft = draftFor(chat.session);
    ui.pendingImages.replaceChildren();
    draft.images.forEach((image, index) => {
      ui.pendingImages.append(
        h(
          "div",
          { class: "pending-image" },
          h("img", { class: "thumb", src: image.preview }),
          h("button", {
            text: "✕",
            on: {
              click: () => {
                draft.images.splice(index, 1);
                renderPendingImages(chat);
                updateSendButton();
              },
            },
          }),
        ),
      );
    });
    draft.attachmentPaths.forEach((path, index) => {
      const image = h("img", { class: "thumb" });
      loadImage(chat.session, path, image);
      ui.pendingImages.append(
        h(
          "div",
          { class: "pending-image" },
          image,
          h("button", {
            text: "✕",
            on: {
              click: () => {
                draft.attachmentPaths.splice(index, 1);
                renderPendingImages(chat);
                updateSendButton();
              },
            },
          }),
        ),
      );
    });
  }

  async function sendMessage(chat) {
    const draft = draftFor(chat.session);
    const text = ui.textarea.value;
    if (!text.trim() && !draft.images.length && !draft.attachmentPaths.length) return;
    ui.sending = true;
    updateSendButton();
    try {
      await request("send", {
        session: chat.session,
        text,
        images: draft.images.map((image) => ({ type: image.type, data: image.data })),
        attachmentPaths: draft.attachmentPaths,
        skills: draft.skills,
        chatReferences: draft.chatReferences,
      });
      app.drafts.delete(chat.session);
      if (isCurrent(chat)) {
        ui.textarea.value = "";
        autosize();
        renderPendingImages(chat);
        ui.suggestions.replaceChildren();
        scrollToBottom();
      }
    } catch (error) {
      toast(`发送失败：${errorText(error)}`);
    } finally {
      ui.sending = false;
      updateSendButton();
    }
  }

  function stopChat(chat) {
    request("stop", { session: chat.session }).catch((error) => toast(`停止失败：${errorText(error)}`));
  }

  function editMessage(chat, index) {
    request("editMessage", { session: chat.session, index })
      .then((result) => {
        const draft = draftFor(result.session);
        draft.text = result.text || "";
        draft.attachmentPaths = result.attachments || [];
        draft.skills = result.skills || [];
        draft.chatReferences = result.chatReferences || [];
        draft.images = [];
        if (result.session !== chat.session) {
          toast("已在分叉的新对话中编辑这条消息");
          navigate({ name: "chat", session: result.session });
        } else if (isCurrent(chat)) {
          ui.textarea.value = draft.text;
          autosize();
          renderPendingImages(chat);
          updateSendButton();
          ui.textarea.focus();
        }
      })
      .catch((error) => toast(`无法编辑：${errorText(error)}`));
  }

  // ---------------------------------------------------------------- slash commands and skills

  function loadCommands(chat) {
    let entry = app.commands.get(chat.session);
    if (entry && (entry.data || entry.loading)) return entry;
    entry = { loading: true, data: null };
    app.commands.set(chat.session, entry);
    const fetch = (attempt) =>
      request("commands", { session: chat.session })
        .then((result) => {
          entry.data = result;
          if (result.loading && attempt < 8) setTimeout(() => fetch(attempt + 1), 1500);
          else entry.loading = false;
          if (isCurrent(chat)) updateSuggestions(chat);
        })
        .catch(() => {
          entry.loading = false;
          app.commands.delete(chat.session);
        });
    fetch(0);
    return entry;
  }

  function updateSuggestions(chat) {
    if (!ui.suggestions) return;
    ui.suggestions.replaceChildren();
    const text = ui.textarea.value;
    const cursor = ui.textarea.selectionStart;
    const before = text.slice(0, cursor);
    const slash = text.match(/^\/([^\s]*)$/);
    const skill = before.match(/(^|\s)\$([\w.-]*)$/);
    if (!slash && !skill) return;
    const entry = loadCommands(chat);
    const data = entry.data;
    const box = h("div", { class: "suggestions" });
    if (!data) {
      box.append(h("div", { class: "suggestion" }, h("small", { text: "加载中…" })));
      ui.suggestions.append(box);
      return;
    }
    if (slash) {
      const query = slash[1].toLowerCase();
      const matches = (data.commands || []).filter(
        (command) =>
          command.name.toLowerCase().includes(query) ||
          (command.aliases || []).some((alias) => alias.toLowerCase().includes(query)),
      );
      for (const command of matches.slice(0, 40)) {
        box.append(
          h(
            "button",
            {
              class: "suggestion",
              on: {
                click: () => {
                  ui.textarea.value = `/${command.name} `;
                  draftFor(chat.session).text = ui.textarea.value;
                  ui.suggestions.replaceChildren();
                  autosize();
                  updateSendButton();
                  ui.textarea.focus();
                },
              },
            },
            h("b", { text: `/${command.name}` }),
            command.description ? h("small", { text: command.description }) : null,
          ),
        );
      }
    } else {
      const query = skill[2].toLowerCase();
      const matches = (data.skills || []).filter((item) => item.name.toLowerCase().includes(query));
      for (const item of matches.slice(0, 40)) {
        box.append(
          h(
            "button",
            {
              class: "suggestion",
              on: {
                click: () => {
                  const start = cursor - skill[2].length - 1;
                  ui.textarea.value = `${text.slice(0, start)}$${item.name} ${text.slice(cursor)}`;
                  const draft = draftFor(chat.session);
                  draft.text = ui.textarea.value;
                  if (item.path && !draft.skills.some((known) => known.name === item.name)) {
                    draft.skills.push({ name: item.name, path: item.path });
                  }
                  ui.suggestions.replaceChildren();
                  autosize();
                  updateSendButton();
                  ui.textarea.focus();
                },
              },
            },
            h("b", { text: `$${item.name}` }),
            item.description ? h("small", { text: item.description }) : null,
          ),
        );
      }
    }
    if (!box.children.length) {
      box.append(h("div", { class: "suggestion" }, h("small", { text: entry.loading ? "加载中…" : "没有匹配项" })));
    }
    ui.suggestions.append(box);
  }

  // ---------------------------------------------------------------- chat sheets

  function chatMenu() {
    const view = app.view;
    const chat = chatData(view.session, null);
    const state = chat.state || {};
    const agent = agentInfo(state.kind);
    const subagents = state.subagents || [];
    actionSheet(state.title || "对话", [
      { label: "模型与权限", run: () => settingsSheet(chat) },
      (state.backgroundTasks || []).length ? { label: "后台任务", run: () => tasksSheet(chat) } : null,
      subagents.length ? { label: `子代理（${subagents.length}）`, run: () => subagentsSheet(chat) } : null,
      agent && agent.hasUsage ? { label: "额度", run: usageSheet } : null,
      { label: "重命名", run: () => renameSession(view.session, state.title) },
      { label: state.pinned ? "取消置顶" : "置顶", run: () => runAction("pin", { session: view.session, value: !state.pinned }) },
      {
        label: state.archived ? "取消归档" : "归档",
        run: () => runAction("archive", { session: view.session, value: !state.archived }),
      },
      { label: "分叉对话", run: () => forkSession(view.session) },
      { label: "删除对话", danger: true, run: () => deleteSession(view.session) },
    ]);
  }

  function subagentsSheet(chat) {
    const subagents = (chat.state && chat.state.subagents) || [];
    actionSheet(
      "子代理",
      subagents.map((subagent) => {
        const tool = chat.entries.find((entry) => entry.type === "tool" && entry.id === subagent.id);
        const status = subagent.running ? "运行中" : { completed: "已完成", interrupted: "已中断", errored: "出错" }[subagent.status] || "";
        return {
          label: tool ? brief(tool.call.input) || "子代理" : "子代理",
          detail: status,
          run: () => navigate({ name: "chat", session: chat.session, subagent: subagent.id }),
        };
      }),
    );
  }

  function tasksSheet(chat) {
    const tasks = (chat.state && chat.state.backgroundTasks) || [];
    const canStop = chat.state && chat.state.canStopTasks;
    sheet((panel, close) => {
      panel.append(h("h3", { text: "后台任务" }));
      if (!tasks.length) panel.append(h("div", { class: "empty", text: "没有正在运行的后台任务" }));
      for (const task of tasks) {
        panel.append(
          h(
            "div",
            { class: "item" },
            h(
              "div",
              { style: "flex:1;min-width:0" },
              task.description || task.taskId,
              h("small", { text: { shell: "终端", agent: "子代理", other: "其他" }[task.kind] || "" }),
            ),
            canStop
              ? h("button", {
                  class: "button danger",
                  text: "停止",
                  on: {
                    click: () => {
                      close();
                      runAction("stopTask", { session: chat.session, task: task.taskId });
                    },
                  },
                })
              : null,
          ),
        );
      }
    });
  }

  function settingsSheet(chat) {
    const state = chat.state;
    if (!state) return;
    const agent = agentInfo(state.kind);
    sheet((panel) => {
      panel.append(h("h3", { text: "模型与权限" }));
      const body = h("div", null, h("div", { class: "empty", text: "正在加载模型…" }));
      panel.append(body);
      const draw = (models, loading) => {
        const settings = (chat.state && chat.state.settings) || state.settings || {};
        body.replaceChildren();
        const model = models.find((item) => item.id === settings.model) || null;
        const modelSelect = h("select");
        modelSelect.append(h("option", { value: "", text: loading ? "默认模型（加载中…）" : "默认模型" }));
        for (const item of models) modelSelect.append(h("option", { value: item.id, text: item.label || item.id }));
        modelSelect.value = settings.model || "";
        modelSelect.addEventListener("change", () => {
          if (!modelSelect.value) return;
          request("settings", { session: chat.session, model: modelSelect.value })
            .then(() => setTimeout(() => draw(models, false), 150))
            .catch((error) => toast(`切换失败：${errorText(error)}`));
        });
        body.append(h("div", { class: "field" }, h("label", { text: "模型" }), modelSelect));
        const levels = model ? model.reasoningLevels || [] : [];
        if (levels.length) {
          const select = h("select");
          for (const level of levels) select.append(h("option", { value: level, text: REASONING_LABEL[level] || level }));
          select.value = settings.reasoning || levels[0];
          select.addEventListener("change", () =>
            runAction("settings", { session: chat.session, reasoning: select.value }),
          );
          body.append(h("div", { class: "field" }, h("label", { text: "推理强度" }), select));
        }
        for (const option of model ? model.options || [] : []) {
          const select = h("select");
          for (const choice of option.choices || []) select.append(h("option", { value: choice.id, text: choice.label }));
          const current = settings.options && settings.options[option.id];
          select.value = typeof current === "string" ? current : option.defaultChoice;
          select.addEventListener("change", () =>
            runAction("settings", { session: chat.session, option: [option.id, select.value] }),
          );
          body.append(h("div", { class: "field" }, h("label", { text: option.label }), select));
        }
        const permissions = agent ? agent.permissions || [] : [];
        if (permissions.length) {
          const select = h("select");
          for (const mode of permissions) select.append(h("option", { value: mode, text: PERMISSION_LABEL[mode] || mode }));
          select.value = settings.permission;
          select.addEventListener("change", () =>
            runAction("settings", { session: chat.session, permission: select.value }),
          );
          body.append(h("div", { class: "field" }, h("label", { text: "权限" }), select));
        }
      };
      const load = (attempt) =>
        request("models", { kind: state.kind })
          .then((result) => {
            draw(result.models || [], result.loading);
            if (result.loading && attempt < 8) setTimeout(() => load(attempt + 1), 1500);
          })
          .catch((error) => {
            body.replaceChildren(h("div", { class: "empty", text: `无法加载模型：${errorText(error)}` }));
          });
      load(0);
    });
  }

  // ---------------------------------------------------------------- notifications

  function scheduleNotificationSpeech(message) {
    if (!speechSupported) return;
    // Ade sends the finished notify before the 60ms entry flush; delay so a just-finished reply is spoken first.
    setTimeout(() => {
      if (document.visibilityState !== "visible") return;
      speakPlain(`${message.title}：${message.body}`, false);
    }, 250);
  }

  function onNotify(message) {
    const open = app.view.name === "chat" && app.view.session === message.session && document.visibilityState === "visible";
    if (open) {
      scheduleNotificationSpeech(message);
      return;
    }
    toast(`${message.title}：${message.body}`, () => navigate({ name: "chat", session: message.session }));
    scheduleNotificationSpeech(message);
  }

  function base64UrlToBytes(text) {
    const padded = text.replace(/-/g, "+").replace(/_/g, "/") + "===".slice((text.length + 3) % 4);
    const binary = atob(padded);
    return Uint8Array.from(binary, (char) => char.charCodeAt(0));
  }

  function bytesEqual(left, right) {
    if (!left || !right || left.byteLength !== right.byteLength) return false;
    const a = new Uint8Array(left);
    const b = new Uint8Array(right);
    return a.every((value, index) => value === b[index]);
  }

  async function currentSubscription(create) {
    if (!("serviceWorker" in navigator) || !("PushManager" in window)) {
      throw new Error("这个浏览器不支持推送通知。iPhone 需要先“添加到主屏幕”，再从主屏幕打开。");
    }
    const registration = await navigator.serviceWorker.ready;
    let subscription = await registration.pushManager.getSubscription();
    if (!create) return subscription;
    const key = base64UrlToBytes((await (await fetch("/vapid", { cache: "no-store" })).text()).trim());
    if (subscription && !bytesEqual(subscription.options.applicationServerKey, key.buffer)) {
      await subscription.unsubscribe();
      subscription = null;
    }
    if (!subscription) {
      subscription = await registration.pushManager.subscribe({ userVisibleOnly: true, applicationServerKey: key });
    }
    return subscription;
  }

  async function enablePush() {
    try {
      if (!("Notification" in window)) throw new Error("这个浏览器不支持通知。iPhone 需要先“添加到主屏幕”。");
      const permission = await Notification.requestPermission();
      if (permission !== "granted") throw new Error("没有获得通知权限");
      const subscription = await currentSubscription(true);
      await request("registerPush", { subscription: subscription.toJSON() });
      localStorage.setItem(PUSH_KEY, "on");
      toast("已开启通知");
    } catch (error) {
      toast(`开启通知失败：${errorText(error)}`);
    }
  }

  async function disablePush() {
    localStorage.removeItem(PUSH_KEY);
    try {
      const subscription = await currentSubscription(false);
      if (subscription) {
        await request("unregisterPush", { endpoint: subscription.endpoint }).catch(() => {});
        await subscription.unsubscribe();
      }
    } catch (error) {
      toast(`关闭通知失败：${errorText(error)}`);
    }
  }

  // Ade may have forgotten the subscription (pairing reset or a new install), so offer it again.
  function refreshPushSubscription() {
    if (localStorage.getItem(PUSH_KEY) !== "on" || !("Notification" in window) || Notification.permission !== "granted") return;
    currentSubscription(true)
      .then((subscription) => request("registerPush", { subscription: subscription.toJSON() }))
      .catch(() => {});
  }

  // ---------------------------------------------------------------- start

  if ("serviceWorker" in navigator) {
    navigator.serviceWorker
      .register("/sw.js", { updateViaCache: "none" })
      .then((registration) => registration.update())
      .catch(() => {});
    navigator.serviceWorker.addEventListener("message", (event) => {
      if (event.data && event.data.type === "openChat" && event.data.session) {
        navigate({ name: "chat", session: event.data.session });
      }
    });
  }

  const initialChat = new URLSearchParams(location.search).get("chat");
  history.replaceState(app.view, "", "/");
  if (initialChat) {
    app.view = { name: "chat", session: initialChat };
    history.pushState(app.view, "", `/?chat=${encodeURIComponent(initialChat)}`);
  }
  render();
  if (pairing) connect();
})();
