/**
 * Raw IRC Log inspector for zirc (TASK-11.03).
 *
 * Exposes `window.zircRawLog = { open, close, isOpen, append, setFilter,
 * refresh, setEnabled, isEnabled }`. The engine keeps a bounded ring buffer
 * (1000 lines, secrets redacted); this dialog renders the latest 300 matching
 * lines in a monospace list with network/direction/command filters, clean text
 * copy and auto-scroll that pauses when the user scrolls up.
 *
 * Uses only safe DOM APIs (`createElement`/`textContent`), zero HTML sinks and
 * no WebView storage.
 */
(function () {
  "use strict";

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }

  const MAX_DOM_LINES = 300;
  const MAX_BUFFER_ENTRIES = 1000;
  const MAX_COMMAND_FILTER_LEN = 64;
  const FILTER_DEBOUNCE_MS = 250;
  const NEAR_BOTTOM_PX = 24;

  const state = {
    isOpen: false,
    enabled: false,
    entries: [],
    filter: { serverId: "", direction: "", command: "" },
    requestSeq: 0,
    pendingRequestId: null,
    pendingReplace: false,
    loading: false,
    autoScroll: true,
    hasNew: false,
    trigger: null,
    dom: null,
    filterTimer: null,
    statusTimer: null,
    keydownHandler: null,
    focusInHandler: null,
  };

  function emit(type, payload) {
    const detail = {
      type: type,
      payload: payload && typeof payload === "object" ? payload : {},
    };
    try {
      document.dispatchEvent(new CustomEvent("zirc:bridge-out", { detail: detail }));
    } catch (_err) {
      // Ignore DOM event dispatch failures in restricted environments.
    }
    if (typeof window.zircBridgeSend === "function") {
      try {
        window.zircBridgeSend(detail);
      } catch (_err) {
        // Bridge unavailable (e.g. static preview); ignore.
      }
    }
  }

  function make(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function clearNode(node) {
    while (node && node.firstChild) node.removeChild(node.firstChild);
  }

  function safeFocus(node) {
    if (node && typeof node.focus === "function") {
      try {
        node.focus();
        return true;
      } catch (_err) {
        return false;
      }
    }
    return false;
  }

  function isHiddenNode(node) {
    let current = node;
    while (current) {
      if (current.hidden === true) return true;
      if (current.getAttribute && current.getAttribute("aria-hidden") === "true") return true;
      current = current.parentNode;
    }
    return false;
  }

  function focusableIn(root) {
    if (!root || typeof root.querySelectorAll !== "function") return [];
    const selector = 'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])';
    const nodes = Array.prototype.slice.call(root.querySelectorAll(selector));
    return nodes.filter(function (node) {
      if (!node) return false;
      if (node.disabled === true) return false;
      if (node.type === "hidden") return false;
      return !isHiddenNode(node);
    });
  }

  function prefersReducedMotion() {
    try {
      if (typeof window.matchMedia === "function") {
        return window.matchMedia("(prefers-reduced-motion: reduce)").matches === true;
      }
    } catch (_err) {
      // Treat unsupported matchMedia as no reduced-motion preference.
    }
    return false;
  }

  function escapeVisibleControls(text) {
    const raw = String(text === undefined || text === null ? "" : text);
    let out = "";
    for (let i = 0; i < raw.length; i += 1) {
      const code = raw.charCodeAt(i);
      if (
        code < 0x20 ||
        code === 0x7f ||
        (code >= 0x80 && code <= 0x9f) ||
        code === 0x061c ||
        (code >= 0x200e && code <= 0x200f) ||
        (code >= 0x202a && code <= 0x202e) ||
        (code >= 0x2066 && code <= 0x2069)
      ) {
        const hex = code.toString(16).toUpperCase();
        out += code <= 0xff ? "\\x" + (hex.length < 2 ? "0" + hex : hex) : "\\u{" + hex + "}";
      } else {
        out += raw.charAt(i);
      }
    }
    return out;
  }

  function formatTimestamp(ts) {
    const value = typeof ts === "number" && Number.isFinite(ts) && ts > 0 ? ts : 0;
    if (!value) return "--:--:--.---";
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) return "--:--:--.---";
    function pad(num, width) {
      let text = String(num);
      while (text.length < width) text = "0" + text;
      return text;
    }
    return (
      pad(date.getHours(), 2) +
      ":" +
      pad(date.getMinutes(), 2) +
      ":" +
      pad(date.getSeconds(), 2) +
      "." +
      pad(date.getMilliseconds(), 3)
    );
  }

  function commandToken(line) {
    let rest = String(line || "");
    if (rest.charAt(0) === "@") {
      const space = rest.indexOf(" ");
      if (space < 0) return "";
      rest = rest.slice(space + 1);
    }
    while (rest.charAt(0) === ":") {
      const space = rest.indexOf(" ");
      if (space < 0) return "";
      rest = rest.slice(space + 1);
    }
    const match = /^(\S+)/.exec(rest);
    return match ? match[1] : "";
  }

  function normalizeEntry(raw) {
    if (!raw || typeof raw !== "object") return null;
    const serverId =
      typeof raw.server_id === "number" && Number.isFinite(raw.server_id)
        ? String(Math.floor(raw.server_id))
        : typeof raw.server_id === "string" && raw.server_id.length > 0
          ? raw.server_id
          : "";
    if (!serverId) return null;
    const directionRaw = typeof raw.direction === "string" ? raw.direction.toLowerCase() : "";
    if (directionRaw !== "in" && directionRaw !== "out") return null;
    if (typeof raw.line !== "string") return null;
    const timestamp =
      typeof raw.timestamp_ms === "number" && Number.isFinite(raw.timestamp_ms)
        ? Math.max(0, Math.floor(raw.timestamp_ms))
        : 0;
    return {
      serverId: serverId,
      direction: directionRaw,
      line: raw.line,
      timestampMs: timestamp,
    };
  }

  function filteredEntries() {
    const serverId = state.filter.serverId;
    const direction = state.filter.direction;
    const needle = state.filter.command.trim().toUpperCase();
    return state.entries.filter(function (entry) {
      if (serverId && entry.serverId !== serverId) return false;
      if (direction && entry.direction !== direction) return false;
      if (needle) {
        const token = commandToken(entry.line).toUpperCase();
        if (token.indexOf(needle) !== 0) return false;
      }
      return true;
    });
  }

  function visibleEntries() {
    const list = filteredEntries();
    if (list.length <= MAX_DOM_LINES) return list;
    return list.slice(list.length - MAX_DOM_LINES);
  }

  function updateCount() {
    const dom = state.dom;
    if (!dom || !dom.count) return;
    const total = filteredEntries().length;
    const shown = Math.min(total, MAX_DOM_LINES);
    dom.count.textContent = t("raw_log.status", { shown: shown, total: total });
  }

  function setStatus(message) {
    const dom = state.dom;
    if (!dom || !dom.status) return;
    dom.status.textContent = message || "";
    if (state.statusTimer) {
      clearTimeout(state.statusTimer);
      state.statusTimer = null;
    }
    if (message) {
      state.statusTimer = setTimeout(function () {
        state.statusTimer = null;
        if (state.dom && state.dom.status) state.dom.status.textContent = "";
      }, 2500);
    }
  }

  function isNearBottom(list) {
    if (!list) return true;
    const scrollHeight = Number(list.scrollHeight) || 0;
    const clientHeight = Number(list.clientHeight) || 0;
    const scrollTop = Number(list.scrollTop) || 0;
    return scrollHeight - clientHeight - scrollTop <= NEAR_BOTTOM_PX;
  }

  function scrollListToBottom() {
    const dom = state.dom;
    if (!dom || !dom.list) return;
    state.hasNew = false;
    if (dom.jump) dom.jump.hidden = true;
    const target = Number(dom.list.scrollHeight) || 0;
    try {
      if (typeof dom.list.scrollTo === "function") {
        dom.list.scrollTo({
          top: target,
          behavior: prefersReducedMotion() ? "auto" : "smooth",
        });
      } else {
        dom.list.scrollTop = target;
      }
    } catch (_err) {
      dom.list.scrollTop = target;
    }
  }

  function renderList() {
    const dom = state.dom;
    if (!dom || !dom.list) return;
    const list = dom.list;
    const previousTop = Number(list.scrollTop) || 0;
    const wasNearBottom = isNearBottom(list);
    clearNode(list);
    const entries = visibleEntries();
    for (let i = 0; i < entries.length; i += 1) {
      const entry = entries[i];
      const lineNode = make("div", "zirc-raw-log-line");
      if (entry.direction === "in") lineNode.classList.add("is-in");
      else lineNode.classList.add("is-out");
      lineNode.setAttribute("dir", "ltr");

      const timeNode = make("span", "zirc-raw-log-time", formatTimestamp(entry.timestampMs));
      const dirNode = make("span", "zirc-raw-log-dir");
      if (entry.direction === "in") {
        dirNode.classList.add("is-in");
        dirNode.textContent = t("raw_log.entry_in");
        lineNode.setAttribute("aria-label", t("raw_log.line_in_aria"));
      } else {
        dirNode.classList.add("is-out");
        dirNode.textContent = t("raw_log.entry_out");
        lineNode.setAttribute("aria-label", t("raw_log.line_out_aria"));
      }
      const textNode = make("span", "zirc-raw-log-text", escapeVisibleControls(entry.line));
      lineNode.appendChild(timeNode);
      lineNode.appendChild(dirNode);
      lineNode.appendChild(textNode);
      list.appendChild(lineNode);
    }
    const empty = state.enabled && entries.length === 0 && !state.loading;
    if (dom.empty) {
      dom.empty.hidden = !empty;
      dom.empty.textContent = empty ? t("raw_log.empty") : "";
    }
    if (dom.loading) dom.loading.hidden = !state.loading || entries.length > 0;
    if (dom.jump) {
      if (!state.hasNew || state.autoScroll) dom.jump.hidden = true;
      else dom.jump.hidden = false;
    }
    updateCount();
    if (state.autoScroll && wasNearBottom) {
      try {
        list.scrollTop = Number(list.scrollHeight) || 0;
      } catch (_err) {
        // Ignore read-only scrollTop in minimal harnesses.
      }
    } else if (!state.autoScroll) {
      try {
        list.scrollTop = previousTop;
      } catch (_err) {
        // Ignore read-only scrollTop in minimal harnesses.
      }
    }
  }

  function updateEnabledVisibility() {
    const dom = state.dom;
    if (!dom) return;
    dom.disabledBox.hidden = state.enabled;
    dom.toolbar.hidden = !state.enabled;
    dom.list.hidden = !state.enabled;
    dom.empty.hidden = true;
    dom.loading.hidden = true;
    dom.footer.hidden = !state.enabled;
    if (dom.refresh) dom.refresh.disabled = !state.enabled;
    if (dom.copy) dom.copy.disabled = !state.enabled;
    if (dom.networkSelect) dom.networkSelect.disabled = !state.enabled;
    if (dom.directionSelect) dom.directionSelect.disabled = !state.enabled;
    if (dom.commandInput) dom.commandInput.disabled = !state.enabled;
  }

  function populateNetworkOptions() {
    const dom = state.dom;
    if (!dom || !dom.networkSelect) return;
    const select = dom.networkSelect;
    clearNode(select);
    const allOption = document.createElement("option");
    allOption.value = "";
    allOption.textContent = t("raw_log.filter.network_all");
    select.appendChild(allOption);
    let profiles = [];
    const commands = window.zircCommands;
    if (commands && typeof commands.listServerProfiles === "function") {
      try {
        const list = commands.listServerProfiles();
        if (Array.isArray(list)) profiles = list;
      } catch (_err) {
        profiles = [];
      }
    }
    for (let i = 0; i < profiles.length; i += 1) {
      const profile = profiles[i];
      if (!profile || profile.server_id === undefined || profile.server_id === null) continue;
      const opt = document.createElement("option");
      opt.value = String(profile.server_id);
      opt.textContent = profile.name || profile.profile_id || String(profile.server_id);
      select.appendChild(opt);
    }
    const selected = state.filter.serverId;
    select.value = selected || "";
    if (select.value !== (selected || "")) {
      state.filter.serverId = select.value || "";
    }
  }

  function syncLabels() {
    const dom = state.dom;
    if (!dom) return;
    dom.title.textContent = t("raw_log.title");
    dom.subtitle.textContent = t("raw_log.subtitle");
    dom.modal.setAttribute("aria-label", t("raw_log.title"));
    dom.closeBtn.setAttribute("aria-label", t("raw_log.close"));
    dom.closeBtn.title = t("raw_log.close");
    dom.toolbar.setAttribute("aria-label", t("raw_log.filter_aria"));
    dom.networkLabel.textContent = t("raw_log.filter.network_label");
    dom.directionLabel.textContent = t("raw_log.filter.direction_label");
    dom.commandLabel.textContent = t("raw_log.filter.command_label");
    dom.commandInput.placeholder = t("raw_log.filter.command_placeholder");
    dom.commandInput.setAttribute("aria-label", t("raw_log.filter.command_label"));
    dom.networkSelect.setAttribute("aria-label", t("raw_log.filter.network_label"));
    dom.directionSelect.setAttribute("aria-label", t("raw_log.filter.direction_label"));
    dom.refresh.textContent = t("raw_log.refresh");
    dom.refresh.setAttribute("aria-label", t("raw_log.refresh_aria"));
    dom.copy.textContent = t("raw_log.copy");
    dom.copy.setAttribute("aria-label", t("raw_log.copy_aria"));
    dom.list.setAttribute("aria-label", t("raw_log.log_aria"));
    dom.jump.textContent = t("raw_log.jump_bottom");
    dom.disabledTitle.textContent = t("raw_log.disabled.title");
    dom.disabledBody.textContent = t("raw_log.disabled.body");
    dom.disabledBtn.textContent = t("raw_log.disabled.settings_button");
    dom.loading.textContent = t("raw_log.loading");
    const directionSelect = dom.directionSelect;
    if (directionSelect && directionSelect.options && directionSelect.options.length >= 4) {
      directionSelect.options[0].textContent = t("raw_log.filter.direction_all");
      directionSelect.options[1].textContent = t("raw_log.filter.direction_in");
      directionSelect.options[2].textContent = t("raw_log.filter.direction_out");
    }
    populateNetworkOptions();
  }

  function buildDom() {
    if (state.dom) return state.dom;
    const root = make("div", "zirc-modal-backdrop zirc-raw-log-backdrop");
    root.setAttribute("aria-hidden", "true");
    root.hidden = true;

    const modal = make("div", "zirc-modal zirc-raw-log");
    modal.setAttribute("role", "dialog");
    modal.setAttribute("aria-modal", "true");
    modal.setAttribute("aria-labelledby", "raw-log-title");
    modal.setAttribute("tabindex", "-1");

    const header = make("div", "zirc-raw-log-header");
    const headingWrap = make("div", "zirc-raw-log-heading");
    const title = make("h3", "zirc-raw-log-title");
    title.id = "raw-log-title";
    const subtitle = make("p", "zirc-raw-log-subtitle");
    headingWrap.appendChild(title);
    headingWrap.appendChild(subtitle);
    const closeBtn = make("button", "zirc-icon-btn zirc-raw-log-close", "×");
    closeBtn.type = "button";
    closeBtn.addEventListener("click", function () {
      close(true);
    });
    header.appendChild(headingWrap);
    header.appendChild(closeBtn);
    modal.appendChild(header);

    const disabledBox = make("div", "zirc-raw-log-disabled");
    disabledBox.hidden = true;
    const disabledTitle = make("h4", "zirc-raw-log-disabled-title");
    const disabledBody = make("p", "zirc-raw-log-disabled-body");
    const disabledBtn = make("button", "zirc-btn-secondary zirc-raw-log-disabled-btn");
    disabledBtn.type = "button";
    disabledBtn.addEventListener("click", function () {
      close(false);
      const settings = window.zircSettings;
      if (settings && typeof settings.open === "function") {
        try {
          settings.open("advanced");
        } catch (_err) {
          // Best-effort navigation back to settings.
        }
      }
    });
    disabledBox.appendChild(disabledTitle);
    disabledBox.appendChild(disabledBody);
    disabledBox.appendChild(disabledBtn);
    modal.appendChild(disabledBox);

    const toolbar = make("div", "zirc-raw-log-filter");
    toolbar.setAttribute("role", "group");

    const networkField = make("div", "zirc-raw-log-field");
    const networkLabel = make("label", "zirc-raw-log-label");
    networkLabel.setAttribute("for", "raw-log-network");
    const networkSelect = make("select", "zirc-input zirc-select zirc-raw-log-select");
    networkSelect.id = "raw-log-network";
    networkField.appendChild(networkLabel);
    networkField.appendChild(networkSelect);

    const directionField = make("div", "zirc-raw-log-field");
    const directionLabel = make("label", "zirc-raw-log-label");
    directionLabel.setAttribute("for", "raw-log-direction");
    const directionSelect = make("select", "zirc-input zirc-select zirc-raw-log-select");
    directionSelect.id = "raw-log-direction";
    const dirAll = document.createElement("option");
    dirAll.value = "";
    const dirIn = document.createElement("option");
    dirIn.value = "in";
    const dirOut = document.createElement("option");
    dirOut.value = "out";
    directionSelect.appendChild(dirAll);
    directionSelect.appendChild(dirIn);
    directionSelect.appendChild(dirOut);
    directionField.appendChild(directionLabel);
    directionField.appendChild(directionSelect);

    const commandField = make("div", "zirc-raw-log-field zirc-raw-log-field-command");
    const commandLabel = make("label", "zirc-raw-log-label");
    commandLabel.setAttribute("for", "raw-log-command");
    const commandInput = make("input", "zirc-input zirc-raw-log-command");
    commandInput.type = "search";
    commandInput.id = "raw-log-command";
    commandInput.autocomplete = "off";
    commandInput.spellcheck = false;
    commandInput.maxLength = MAX_COMMAND_FILTER_LEN;
    commandField.appendChild(commandLabel);
    commandField.appendChild(commandInput);

    const actions = make("div", "zirc-raw-log-actions");
    const refreshBtn = make("button", "zirc-btn-secondary zirc-raw-log-refresh");
    refreshBtn.type = "button";
    const copyBtn = make("button", "zirc-btn-secondary zirc-raw-log-copy");
    copyBtn.type = "button";
    const status = make("span", "zirc-raw-log-status");
    status.setAttribute("role", "status");
    status.setAttribute("aria-live", "polite");
    actions.appendChild(refreshBtn);
    actions.appendChild(copyBtn);
    actions.appendChild(status);

    toolbar.appendChild(networkField);
    toolbar.appendChild(directionField);
    toolbar.appendChild(commandField);
    toolbar.appendChild(actions);
    modal.appendChild(toolbar);

    const loading = make("p", "zirc-raw-log-loading");
    loading.setAttribute("role", "status");
    loading.hidden = true;
    modal.appendChild(loading);

    const empty = make("p", "zirc-raw-log-empty");
    empty.hidden = true;
    modal.appendChild(empty);

    const list = make("div", "zirc-raw-log-list");
    list.setAttribute("role", "log");
    list.setAttribute("aria-live", "off");
    list.setAttribute("tabindex", "0");
    list.setAttribute("dir", "ltr");
    modal.appendChild(list);

    const footer = make("div", "zirc-raw-log-footer");
    const count = make("span", "zirc-raw-log-count");
    const jump = make("button", "zirc-btn-secondary zirc-raw-log-jump");
    jump.type = "button";
    jump.hidden = true;
    jump.addEventListener("click", function () {
      state.autoScroll = true;
      scrollListToBottom();
    });
    footer.appendChild(count);
    footer.appendChild(jump);
    modal.appendChild(footer);

    root.appendChild(modal);

    root.addEventListener("click", function (event) {
      if (event && event.target === root) close(true);
    });

    networkSelect.addEventListener("change", function () {
      state.filter.serverId = networkSelect.value;
      onFilterChanged();
    });
    directionSelect.addEventListener("change", function () {
      state.filter.direction = directionSelect.value;
      onFilterChanged();
    });
    commandInput.addEventListener("input", function () {
      let value = commandInput.value.trim();
      if (value.length > MAX_COMMAND_FILTER_LEN) value = value.slice(0, MAX_COMMAND_FILTER_LEN);
      state.filter.command = value;
      renderList();
      if (state.filterTimer) clearTimeout(state.filterTimer);
      state.filterTimer = setTimeout(function () {
        state.filterTimer = null;
        if (state.isOpen && state.enabled) requestRawLog();
      }, FILTER_DEBOUNCE_MS);
    });
    refreshBtn.addEventListener("click", function () {
      if (state.enabled) requestRawLog();
    });
    copyBtn.addEventListener("click", function () {
      copyVisibleText();
    });
    list.addEventListener("scroll", function () {
      const nearBottom = isNearBottom(list);
      state.autoScroll = nearBottom;
      if (nearBottom) state.hasNew = false;
      if (state.dom && state.dom.jump) {
        if (state.hasNew && !nearBottom) state.dom.jump.hidden = false;
        else state.dom.jump.hidden = true;
      }
    });

    const dom = {
      root: root,
      modal: modal,
      title: title,
      subtitle: subtitle,
      closeBtn: closeBtn,
      disabledBox: disabledBox,
      disabledTitle: disabledTitle,
      disabledBody: disabledBody,
      disabledBtn: disabledBtn,
      toolbar: toolbar,
      networkLabel: networkLabel,
      networkSelect: networkSelect,
      directionLabel: directionLabel,
      directionSelect: directionSelect,
      commandLabel: commandLabel,
      commandInput: commandInput,
      refresh: refreshBtn,
      copy: copyBtn,
      status: status,
      loading: loading,
      empty: empty,
      list: list,
      footer: footer,
      count: count,
      jump: jump,
    };
    state.dom = dom;
    const host = document.getElementById("raw-log-container") || document.body;
    host.appendChild(root);
    return dom;
  }

  function onFilterChanged() {
    state.autoScroll = true;
    state.hasNew = false;
    if (state.dom && state.dom.jump) state.dom.jump.hidden = true;
    renderList();
    if (state.enabled) requestRawLog();
  }

  function requestRawLog() {
    if (!state.enabled) return;
    state.requestSeq += 1;
    const requestId = state.requestSeq;
    state.pendingRequestId = requestId;
    state.pendingReplace = true;
    state.loading = true;
    state.autoScroll = true;
    state.hasNew = false;
    if (state.dom) {
      if (state.dom.empty) state.dom.empty.hidden = true;
      if (state.dom.loading) state.dom.loading.hidden = false;
      if (state.dom.jump) state.dom.jump.hidden = true;
    }
    renderList();
    const payload = {
      request_id: requestId,
      limit: MAX_BUFFER_ENTRIES,
    };
    if (state.filter.serverId) {
      const numeric = Number(state.filter.serverId);
      payload.server_id = Number.isFinite(numeric) ? numeric : state.filter.serverId;
    } else {
      payload.server_id = null;
    }
    if (state.filter.direction) payload.direction = state.filter.direction;
    const command = state.filter.command.trim();
    if (command) payload.command = command;
    emit("request_raw_log", payload);
  }

  function append(entries, done) {
    if (!Array.isArray(entries)) return;
    if (state.pendingReplace) {
      state.entries = [];
      state.pendingReplace = false;
    }
    let added = false;
    for (let i = 0; i < entries.length; i += 1) {
      const normalized = normalizeEntry(entries[i]);
      if (!normalized) continue;
      state.entries.push(normalized);
      added = true;
    }
    if (state.entries.length > MAX_BUFFER_ENTRIES) {
      state.entries = state.entries.slice(state.entries.length - MAX_BUFFER_ENTRIES);
    }
    if (done !== false) {
      state.loading = false;
      state.pendingRequestId = null;
    }
    if (added && !state.autoScroll) {
      state.hasNew = true;
    }
    if (state.dom) {
      if (state.dom.loading) {
        state.dom.loading.hidden = !state.loading || state.entries.length > 0;
      }
      renderList();
      if (done !== false && state.autoScroll) {
        try {
          state.dom.list.scrollTop = Number(state.dom.list.scrollHeight) || 0;
        } catch (_err) {
          // Ignore read-only scrollTop in minimal harnesses.
        }
      }
    }
  }

  function copyTextFallback(text) {
    try {
      const area = document.createElement("textarea");
      area.value = text;
      area.setAttribute("readonly", "true");
      area.setAttribute("aria-hidden", "true");
      area.style.position = "fixed";
      area.style.top = "-1000px";
      area.style.opacity = "0";
      document.body.appendChild(area);
      if (typeof area.select === "function") area.select();
      let ok = false;
      if (typeof document.execCommand === "function") {
        ok = document.execCommand("copy") === true;
      }
      if (area.parentNode) area.parentNode.removeChild(area);
      return ok;
    } catch (_err) {
      return false;
    }
  }

  function copyPayloadText() {
    const entries = visibleEntries();
    return entries
      .map(function (entry) {
        const dir =
          entry.direction === "in" ? t("raw_log.entry_in") : t("raw_log.entry_out");
        return formatTimestamp(entry.timestampMs) + " [" + dir + "] " + escapeVisibleControls(entry.line);
      })
      .join("\n");
  }

  function copyVisibleText() {
    if (!state.enabled) return;
    const entries = visibleEntries();
    if (entries.length === 0) {
      setStatus(t("raw_log.copy_empty"));
      return;
    }
    const text = copyPayloadText();
    let handled = false;
    const finish = function (ok) {
      if (handled) return;
      handled = true;
      setStatus(ok ? t("raw_log.copied") : t("raw_log.copy_failed"));
    };
    try {
      if (
        typeof navigator !== "undefined" &&
        navigator.clipboard &&
        typeof navigator.clipboard.writeText === "function"
      ) {
        navigator.clipboard
          .writeText(text)
          .then(function () {
            finish(true);
          })
          .catch(function () {
            finish(copyTextFallback(text));
          });
        return;
      }
    } catch (_err) {
      // Fall through to execCommand fallback.
    }
    finish(copyTextFallback(text));
  }

  function handleKeydown(event) {
    if (!state.isOpen || !state.dom) return;
    if (event.key === "Escape" || event.key === "Esc") {
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      close(true);
      return;
    }
    if (event.key === "Tab") {
      const items = focusableIn(state.dom.modal);
      if (items.length === 0) {
        if (typeof event.preventDefault === "function") event.preventDefault();
        safeFocus(state.dom.modal);
        return;
      }
      const current = items.indexOf(document.activeElement);
      const nextIndex = event.shiftKey
        ? current <= 0
          ? items.length - 1
          : current - 1
        : current < 0 || current >= items.length - 1
          ? 0
          : current + 1;
      if (typeof event.preventDefault === "function") event.preventDefault();
      safeFocus(items[nextIndex]);
    }
  }

  function handleFocusIn(event) {
    if (!state.isOpen || !state.dom) return;
    const target = event ? event.target : null;
    if (target && (target === state.dom.modal || state.dom.modal.contains(target))) return;
    const items = focusableIn(state.dom.modal);
    if (items.length > 0) safeFocus(items[0]);
    else safeFocus(state.dom.modal);
  }

  function handleLocaleChanged() {
    if (!state.dom) return;
    syncLabels();
    if (state.isOpen) {
      updateEnabledVisibility();
      renderList();
    }
  }

  function open(opts) {
    const options = opts && typeof opts === "object" ? opts : {};
    if (state.isOpen) return true;
    const dom = buildDom();
    if (!dom) return false;
    state.trigger = options.trigger || document.activeElement || null;
    if (typeof options.serverId === "string" || typeof options.serverId === "number") {
      state.filter.serverId = String(options.serverId);
    }
    state.filter.direction = "";
    state.filter.command = "";
    state.entries = [];
    state.pendingReplace = false;
    state.loading = false;
    state.autoScroll = true;
    state.hasNew = false;
    state.filterTimer = null;
    syncLabels();
    dom.networkSelect.value = state.filter.serverId || "";
    dom.directionSelect.value = "";
    dom.commandInput.value = "";
    dom.status.textContent = "";
    dom.list.scrollTop = 0;
    clearNode(dom.list);
    dom.root.hidden = false;
    dom.root.setAttribute("aria-hidden", "false");
    state.isOpen = true;
    updateEnabledVisibility();
    if (state.enabled) {
      requestRawLog();
    } else {
      renderList();
    }
    state.keydownHandler = handleKeydown;
    state.focusInHandler = handleFocusIn;
    try {
      document.addEventListener("keydown", state.keydownHandler, true);
      document.addEventListener("focusin", state.focusInHandler, true);
      document.addEventListener("zirc:locale-changed", handleLocaleChanged);
    } catch (_err) {
      // Listener registration is best-effort in minimal DOM environments.
    }
    if (state.enabled && dom.networkSelect) safeFocus(dom.networkSelect);
    else safeFocus(dom.closeBtn);
    return true;
  }

  function close(restoreFocus) {
    if (!state.isOpen) return false;
    state.isOpen = false;
    if (state.filterTimer) {
      clearTimeout(state.filterTimer);
      state.filterTimer = null;
    }
    if (state.statusTimer) {
      clearTimeout(state.statusTimer);
      state.statusTimer = null;
    }
    try {
      if (state.keydownHandler) {
        document.removeEventListener("keydown", state.keydownHandler, true);
      }
      if (state.focusInHandler) {
        document.removeEventListener("focusin", state.focusInHandler, true);
      }
      document.removeEventListener("zirc:locale-changed", handleLocaleChanged);
    } catch (_err) {
      // Best-effort cleanup.
    }
    state.keydownHandler = null;
    state.focusInHandler = null;
    state.pendingRequestId = null;
    if (state.dom) {
      state.dom.root.hidden = true;
      state.dom.root.setAttribute("aria-hidden", "true");
    }
    if (restoreFocus === false) return true;
    const trigger = state.trigger;
    state.trigger = null;
    const settingsButton = document.getElementById("btn-open-settings");
    const target =
      trigger &&
      trigger !== document.body &&
      typeof trigger.focus === "function" &&
      (!trigger.isConnected || trigger.isConnected === true)
        ? trigger
        : settingsButton && typeof settingsButton.focus === "function"
          ? settingsButton
          : null;
    if (target) safeFocus(target);
    return true;
  }

  function isOpen() {
    return state.isOpen;
  }

  function setFilter(filter) {
    if (!filter || typeof filter !== "object") return;
    if (filter.serverId !== undefined) {
      state.filter.serverId =
        filter.serverId === null || filter.serverId === undefined ? "" : String(filter.serverId);
    }
    if (filter.direction !== undefined) {
      const dir = String(filter.direction || "").toLowerCase();
      state.filter.direction = dir === "in" || dir === "out" ? dir : "";
    }
    if (filter.command !== undefined) {
      state.filter.command = String(filter.command || "").trim().slice(0, MAX_COMMAND_FILTER_LEN);
    }
    if (state.dom) {
      state.dom.networkSelect.value = state.filter.serverId;
      state.dom.directionSelect.value = state.filter.direction;
      state.dom.commandInput.value = state.filter.command;
      renderList();
    }
    if (state.isOpen && state.enabled) requestRawLog();
  }

  function refresh() {
    if (state.isOpen && state.enabled) requestRawLog();
  }

  function setEnabled(enabled) {
    const next = enabled === true;
    const changed = next !== state.enabled;
    state.enabled = next;
    if (changed && !next) {
      state.entries = [];
      state.pendingReplace = false;
      state.loading = false;
      state.pendingRequestId = null;
    }
    if (state.dom) {
      updateEnabledVisibility();
      if (state.isOpen) {
        if (state.enabled) {
          requestRawLog();
        } else {
          renderList();
        }
      }
    }
  }

  function isEnabled() {
    return state.enabled;
  }

  window.zircRawLog = Object.freeze({
    open: open,
    close: close,
    isOpen: isOpen,
    append: append,
    setFilter: setFilter,
    refresh: refresh,
    setEnabled: setEnabled,
    isEnabled: isEnabled,
  });
})();
