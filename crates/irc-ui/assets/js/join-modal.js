/**
 * Channel join dialog and `/list` channel browser for zirc (TASK-08.03).
 *
 * Exposes `window.zircJoinModal = { openJoinDialog, openBrowse, handleResults,
 * handleListUnavailable, isListPending, close, isOpen }`.
 * Uses only safe DOM APIs (textContent/createElement), traps focus, closes on
 * Esc/backdrop, keeps focus stable while filtering, and restores focus.
 */
(function () {
  "use strict";

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }

  const DEFAULT_CHANTYPES = "#&+!";
  const CHANNEL_MAX_LEN = 200;
  const KEY_MAX_LEN = 256;
  const TOPIC_MAX_CHARS = 200;
  const LIST_PAGE_SIZE = 200;
  const CLIENT_LIST_TIMEOUT_MS = 12000;

  let active = null;
  let idCounter = 0;

  function nextId(prefix) {
    idCounter += 1;
    return prefix + "-" + String(idCounter);
  }

  function clearNode(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function el(tag, className, attrs) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (attrs) {
      for (const key of Object.keys(attrs)) {
        const value = attrs[key];
        if (value === null || value === undefined || value === false) continue;
        node.setAttribute(key, value === true ? "" : String(value));
      }
    }
    return node;
  }

  function emit(type, payload) {
    const detail = { type: type, payload: payload && typeof payload === "object" ? payload : {} };
    try {
      document.dispatchEvent(new CustomEvent("zirc:bridge-out", { detail: detail }));
    } catch (_err) {
      // Ignore DOM event dispatch failures in restricted environments.
    }
    if (typeof window.zircBridgeSend === "function") {
      try {
        window.zircBridgeSend(detail);
      } catch (_err) {
        // Bridge unavailable (e.g. static HTML preview); ignore.
      }
    }
  }

  function announce(message) {
    const node = document.getElementById("live-announcer");
    if (!node) return;
    node.textContent = message;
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
    const selector =
      'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])';
    const nodes = Array.prototype.slice.call(root.querySelectorAll(selector));
    return nodes.filter(function (node) {
      if (!node) return false;
      if (node.disabled === true) return false;
      if (node.type === "hidden") return false;
      if (isHiddenNode(node)) return false;
      return true;
    });
  }

  function hasControl(value) {
    return /[\u0000-\u001F\u007F]/.test(value);
  }

  function hasWhitespaceOrControl(value) {
    return /[\s\u0000-\u001F\u007F]/.test(value);
  }

  function trimText(value, max) {
    const text = String(value || "");
    if (text.length <= max) return text;
    return text.slice(0, max);
  }

  function resolveActiveServerId() {
    const layout = window.zircLayout;
    if (!layout || typeof layout.getState !== "function") return null;
    try {
      const snapshot = layout.getState();
      if (snapshot && snapshot.activeServerId !== undefined && snapshot.activeServerId !== null) {
        return String(snapshot.activeServerId);
      }
    } catch (_err) {
      // Best-effort lookup.
    }
    return null;
  }

  function resolveChantypes(serverId, explicit) {
    let raw = explicit;
    if (!raw && serverId) {
      const api = window.zircCommands;
      if (api && typeof api.getServerProfile === "function") {
        try {
          const profile = api.getServerProfile(serverId);
          if (profile && typeof profile.chantypes === "string") raw = profile.chantypes;
        } catch (_err) {
          // Best-effort lookup; fall through to default prefixes.
        }
      }
    }
    if (Array.isArray(raw) && raw.length > 0) raw = raw.join("");
    if (typeof raw === "string" && raw.trim().length > 0) {
      // Keep only plausible prefix characters without whitespace/control.
      const cleaned = raw
        .trim()
        .split("")
        .filter(function (ch) {
          return !hasWhitespaceOrControl(ch);
        })
        .join("");
      if (cleaned.length > 0) return cleaned;
    }
    return DEFAULT_CHANTYPES;
  }

  function validateChannelName(value, chantypes) {
    const v = String(value || "").trim();
    if (v.length === 0) return t("join.validation.channel_required");
    if (v.length > CHANNEL_MAX_LEN) return t("join.validation.channel_too_long");
    if (hasWhitespaceOrControl(v)) return t("join.validation.channel_invalid");
    if (v.indexOf(":") >= 0 || v.indexOf(",") >= 0) return t("join.validation.channel_colon");
    const prefixes = chantypes || DEFAULT_CHANTYPES;
    if (prefixes.indexOf(v.charAt(0)) < 0) {
      return t("join.validation.channel_prefix", { prefixes: prefixes.split("").join(" / ") });
    }
    return "";
  }

  function validateKey(value) {
    const v = String(value || "");
    if (v.length > KEY_MAX_LEN) return t("join.validation.key_too_long");
    if (v.length > 0) {
      if (hasWhitespaceOrControl(v) || v.indexOf(":") >= 0) {
        return t("join.validation.key_invalid");
      }
    }
    return "";
  }

  function applyFieldValidation(input, errorEl, message, show) {
    if (!input || !errorEl) return;
    if (show && message) {
      input.classList.add("is-invalid");
      input.setAttribute("aria-invalid", "true");
      errorEl.textContent = message;
      errorEl.hidden = false;
    } else {
      input.classList.remove("is-invalid");
      if (show) input.setAttribute("aria-invalid", "false");
      else input.removeAttribute("aria-invalid");
      errorEl.textContent = "";
      errorEl.hidden = true;
    }
  }

  function updateJoinValidation(s, opts) {
    const force = Boolean(opts && opts.force);
    const nameErr = validateChannelName(s.channelInput.value, s.chantypes);
    const keyVal = s.keyInput.value;
    const keyErr = validateKey(keyVal);
    applyFieldValidation(
      s.channelInput,
      s.channelError,
      nameErr,
      force || s.touched.channel
    );
    applyFieldValidation(
      s.keyInput,
      s.keyError,
      keyErr,
      force || s.touched.key
    );
    return !nameErr && !keyErr;
  }

  // -------------------------------------------------------------------------
  // Channel list browser
  // -------------------------------------------------------------------------

  function normalizeEntry(raw) {
    if (!raw || typeof raw !== "object") return null;
    const rawName = typeof raw.name === "string" ? raw.name.trim() : "";
    if (!rawName) return null;
    const countRaw =
      raw.user_count !== undefined
        ? raw.user_count
        : raw.users !== undefined
          ? raw.users
          : raw.count;
    const countNum = Number(countRaw);
    const userCount =
      Number.isFinite(countNum) && countNum > 0 ? Math.floor(countNum) : 0;
    const topic =
      typeof raw.topic === "string"
        ? trimText(raw.topic, TOPIC_MAX_CHARS)
        : "";
    return {
      name: trimText(rawName, CHANNEL_MAX_LEN),
      userCount: userCount,
      topic: topic,
    };
  }

  function matchUserCount(count, expr) {
    const m = /^(>=|<=|>|<|=)?(\d+)$/.exec(expr);
    if (!m) return false;
    const op = m[1] || "=";
    const target = Number(m[2]);
    if (op === ">=") return count >= target;
    if (op === "<=") return count <= target;
    if (op === ">") return count > target;
    if (op === "<") return count < target;
    return count === target;
  }

  function matchToken(entry, orderNum, token) {
    if (token.startsWith("users:") || token.startsWith("u:")) {
      const expr = token.slice(token.indexOf(":") + 1);
      return matchUserCount(entry.userCount, expr);
    }
    if (token.startsWith("idx:") || token.startsWith("nr:")) {
      const expr = token.slice(token.indexOf(":") + 1);
      return matchUserCount(orderNum, expr);
    }
    if (token.startsWith("name:")) {
      const q = token.slice(5);
      return !q || entry.name.toLowerCase().indexOf(q) >= 0;
    }
    if (token.startsWith("topic:")) {
      const q = token.slice(6);
      return !q || entry.topic.toLowerCase().indexOf(q) >= 0;
    }
    if (/^(>=|<=|>|<)\d+$/.test(token)) {
      return matchUserCount(entry.userCount, token);
    }
    const nameLower = entry.name.toLowerCase();
    const topicLower = entry.topic.toLowerCase();
    const orderStr = String(orderNum);
    const countStr = String(entry.userCount);
    return (
      nameLower.indexOf(token) >= 0 ||
      topicLower.indexOf(token) >= 0 ||
      orderStr === token ||
      countStr === token
    );
  }

  function filteredEntries(s) {
    const raw = s.clientFilter.trim().toLowerCase();
    let out;
    if (!raw) {
      out = s.entries.slice();
    } else {
      const tokens = raw.split(/\s+/).filter(Boolean);
      out = [];
      for (let i = 0; i < s.entries.length; i += 1) {
        const entry = s.entries[i];
        const orderNum = i + 1;
        let ok = true;
        for (let tIdx = 0; tIdx < tokens.length; tIdx += 1) {
          if (!matchToken(entry, orderNum, tokens[tIdx])) {
            ok = false;
            break;
          }
        }
        if (ok) out.push(entry);
      }
    }
    const sortKey = s.sortKey || "index";
    const sortDir = s.sortDir || "asc";
    const mult = sortDir === "desc" ? -1 : 1;
    if (sortKey !== "index" || sortDir !== "asc") {
      const indexed = out.map(function (entry, idx) {
        return { entry: entry, idx: idx };
      });
      indexed.sort(function (a, b) {
        if (sortKey === "users") {
          const diff = a.entry.userCount - b.entry.userCount;
          return diff !== 0 ? diff * mult : a.idx - b.idx;
        }
        if (sortKey === "name") {
          return a.entry.name.localeCompare(b.entry.name) * mult;
        }
        if (sortKey === "topic") {
          return a.entry.topic.localeCompare(b.entry.topic) * mult;
        }
        return (a.idx - b.idx) * mult;
      });
      return indexed.map(function (item) {
        return item.entry;
      });
    }
    return out;
  }

  function visibleRows(s) {
    if (!s.listHost || typeof s.listHost.querySelectorAll !== "function") return [];
    return Array.prototype.slice.call(
      s.listHost.querySelectorAll(".zirc-channel-browser-row")
    );
  }

  function selectRow(s, row, focus) {
    if (!row) return;
    const name = row.getAttribute("data-channel") || "";
    s.selectedName = name;
    const rows = visibleRows(s);
    for (const item of rows) {
      const selected = item === row;
      item.setAttribute("aria-selected", selected ? "true" : "false");
      item.setAttribute("tabindex", selected ? "0" : "-1");
    }
    if (s.listHost) {
      if (row.id) s.listHost.setAttribute("aria-activedescendant", row.id);
      else s.listHost.removeAttribute("aria-activedescendant");
    }
    if (focus) safeFocus(row);
  }

  function moveSelection(s, delta) {
    const rows = visibleRows(s);
    if (rows.length === 0) return;
    let index = rows.findIndex(function (row) {
      return row.getAttribute("data-channel") === s.selectedName;
    });
    if (index < 0) index = delta > 0 ? 0 : rows.length - 1;
    else index = (index + delta + rows.length) % rows.length;
    selectRow(s, rows[index], true);
  }

  function clearListTimer(s) {
    if (s.timeoutTimer !== null && s.timeoutTimer !== undefined) {
      window.clearTimeout(s.timeoutTimer);
      s.timeoutTimer = null;
    }
  }

  function requestList(s, filter) {
    s.listRequested = true;
    s.entries = [];
    s.loading = true;
    s.done = false;
    s.truncated = false;
    s.error = "";
    s.visibleLimit = LIST_PAGE_SIZE;
    s.selectedName = null;
    s.serverFilter = typeof filter === "string" ? filter.trim() : "";
    clearListTimer(s);
    s.timeoutTimer = window.setTimeout(function () {
      s.timeoutTimer = null;
      if (!active || active.state !== s || !s.loading) return;
      s.loading = false;
      s.done = true;
      if (!s.entries || s.entries.length === 0) {
        s.error = t("join.error.timeout");
      }
      renderList(s);
    }, CLIENT_LIST_TIMEOUT_MS);
    const payload = {};
    if (s.serverFilter) payload.filter = s.serverFilter;
    if (s.serverId) payload.server_id = s.serverId;
    emit("list_channels", payload);
    renderList(s);
  }

  function joinEntry(s, name) {
    const clean = typeof name === "string" ? name.trim() : "";
    if (!clean) return;
    const payload = { name: clean };
    if (s.serverId) payload.server_id = s.serverId;
    emit("join_channel", payload);
    announce(t("announce.joining", { name: clean }));
    close(true);
  }

  function renderList(s) {
    if (!s || !s.listHost) return;
    const focusNode = document.activeElement;
    let focusKey = null;
    let focusMore = false;
    if (focusNode && typeof s.listHost.contains === "function" && s.listHost.contains(focusNode)) {
      if (focusNode === s.listMore) focusMore = true;
      else if (focusNode.getAttribute) focusKey = focusNode.getAttribute("data-channel");
    }

    const filtered = filteredEntries(s);
    const visible = filtered.slice(0, s.visibleLimit);
    if (
      !s.selectedName ||
      !visible.some(function (entry) {
        return entry.name === s.selectedName;
      })
    ) {
      s.selectedName = visible.length > 0 ? visible[0].name : null;
    }

    clearNode(s.listHost);
    let selectedRow = null;
    for (let idx = 0; idx < visible.length; idx += 1) {
      const entry = visible[idx];
      const selected = entry.name === s.selectedName;
      const row = el("div", "zirc-channel-browser-row", {
        id: "zirc-join-option-" + idx,
        role: "option",
        tabindex: selected ? "0" : "-1",
        "aria-selected": selected ? "true" : "false",
        "data-channel": entry.name,
      });
      if (selected) selectedRow = row;
      const nameEl = el("span", "zirc-channel-browser-name");
      nameEl.textContent = entry.name;
      const usersEl = el("span", "zirc-channel-browser-users");
      usersEl.textContent = t("join.users_short", { count: entry.userCount });
      const topicEl = el("span", "zirc-channel-browser-topic");
      topicEl.textContent = entry.topic;
      if (entry.topic) topicEl.setAttribute("title", entry.topic);
      const labelParts = [entry.name];
      labelParts.push(t("join.users_count", { count: entry.userCount }));
      if (entry.topic) labelParts.push(entry.topic);
      row.setAttribute("aria-label", labelParts.join(", "));
      row.appendChild(nameEl);
      row.appendChild(usersEl);
      row.appendChild(topicEl);
      row.addEventListener("click", function () {
        if (!active || active.state !== s) return;
        joinEntry(s, entry.name);
      });
      s.listHost.appendChild(row);
    }
    if (selectedRow && selectedRow.id) {
      s.listHost.setAttribute("aria-activedescendant", selectedRow.id);
    } else {
      s.listHost.removeAttribute("aria-activedescendant");
    }

    if (s.listSpinner) {
      s.listSpinner.hidden = !s.loading;
    }
    if (s.listStatus) {
      let statusText = "";
      if (s.loading) {
        statusText = t("join.loading");
        if (s.entries.length > 0) {
          statusText = t("join.loading_count", { count: s.entries.length });
        }
      } else if (s.error) {
        statusText = s.error;
      } else {
        const shown = Math.min(s.visibleLimit, filtered.length);
        statusText = t("join.shown", { shown: shown, total: filtered.length });
        if (s.clientFilter.trim().length > 0 && s.entries.length !== filtered.length) {
          statusText += " " + t("join.all_count", { count: s.entries.length });
        }
        if (s.truncated) {
          statusText += t("join.truncated");
        }
      }
      s.listStatus.textContent = statusText;
      s.listStatus.classList.toggle("is-error", Boolean(s.error) && !s.loading);
    }

    if (s.listEmpty) {
      const showEmpty = visible.length === 0;
      s.listEmpty.hidden = !showEmpty;
      if (showEmpty) {
        if (s.loading) {
          s.listEmpty.textContent = t("join.loading");
        } else if (s.error) {
          s.listEmpty.textContent = s.error;
        } else if (s.clientFilter.trim().length > 0) {
          s.listEmpty.textContent = t("join.empty_filtered");
        } else {
          s.listEmpty.textContent = t("join.empty");
        }
      }
    }

    if (s.listMore) {
      const remaining = Math.max(0, filtered.length - s.visibleLimit);
      s.listMore.hidden = remaining <= 0;
      if (remaining > 0) {
        const step = Math.min(LIST_PAGE_SIZE, remaining);
        s.listMore.textContent = t("join.more", { count: step });
      }
    }

    if (focusKey) {
      const row = visibleRows(s).find(function (item) {
        return item.getAttribute("data-channel") === focusKey;
      });
      if (row) safeFocus(row);
    } else if (focusMore && s.listMore && !s.listMore.hidden) {
      safeFocus(s.listMore);
    }
  }

  function handleResults(payload) {
    if (!active) return;
    const s = active.state;
    const data = payload && typeof payload === "object" ? payload : {};
    const incomingServer =
      data.server_id !== undefined && data.server_id !== null ? String(data.server_id) : "";
    if (incomingServer && s.serverId && incomingServer !== s.serverId) return;
    if (incomingServer && !s.serverId) s.serverId = incomingServer;
    const list = Array.isArray(data.channels) ? data.channels : [];
    for (const raw of list) {
      const entry = normalizeEntry(raw);
      if (entry) s.entries.push(entry);
    }
    if (data.truncated === true) s.truncated = true;
    if (data.done === true) {
      s.done = true;
      s.loading = false;
      clearListTimer(s);
    } else {
      s.loading = true;
    }
    renderList(s);
  }

  function handleListUnavailable(message, code) {
    if (!active) return;
    const s = active.state;
    s.loading = false;
    s.done = true;
    clearListTimer(s);
    let detail = "";
    if (code === "not_connected") {
      detail = t("join.unavailable.not_connected");
    } else if (code === "list_throttled") {
      detail = t("join.unavailable.list_throttled");
    } else if (code === "invalid_list_filter") {
      detail = t("join.unavailable.invalid_list_filter");
    } else if (code === "channel_list_unavailable" || code === "unknown_server") {
      detail = t("join.unavailable.timeout");
    } else if (typeof message === "string" && message.trim().length > 0) {
      detail = message.trim();
    }
    s.error = detail ? t("join.unavailable.prefix", { detail: detail }) : t("join.list_unavailable_fallback");
    renderList(s);
  }

  function isListPending() {
    return Boolean(active && active.state && active.state.loading);
  }

  // -------------------------------------------------------------------------
  // Modal construction
  // -------------------------------------------------------------------------

  function buildModal(options) {
    const serverIdRaw =
      options.serverId !== undefined && options.serverId !== null
        ? options.serverId
        : options.server_id;
    const serverId =
      serverIdRaw !== undefined && serverIdRaw !== null && String(serverIdRaw).trim().length > 0
        ? String(serverIdRaw)
        : resolveActiveServerId();
    const state = {
      serverId: serverId,
      chantypes: resolveChantypes(serverId, options.chantypes),
      activeTab: "join",
      previousFocus: options.trigger ? options.trigger : document.activeElement,
      fallbackFocusId: "btn-join-channel",
      touched: { channel: false, key: false },
      entries: [],
      loading: false,
      done: false,
      truncated: false,
      error: "",
      listRequested: false,
      serverFilter: "",
      clientFilter: typeof options.filter === "string" ? options.filter.trim() : "",
      visibleLimit: LIST_PAGE_SIZE,
      selectedName: null,
      timeoutTimer: null,
      keydownHandler: null,
      focusInHandler: null,
      root: null,
      modal: null,
      tabs: [],
      panels: {},
      channelInput: null,
      channelError: null,
      keyInput: null,
      keyError: null,
      joinForm: null,
      filterInput: null,
      refreshBtn: null,
      listHost: null,
      listStatus: null,
      listSpinner: null,
      listEmpty: null,
      listMore: null,
    };

    const root = el("div", "zirc-modal-backdrop", { "data-zirc-join-modal": "true" });
    const modal = el("div", "zirc-modal zirc-join-modal", {
      role: "dialog",
      "aria-modal": "true",
      "aria-labelledby": "zirc-join-title",
      tabindex: "-1",
    });
    root.appendChild(modal);

    const header = el("div", "zirc-join-header");
    const heading = el("h2", "zirc-join-title", { id: "zirc-join-title" });
    heading.textContent = t("join.title");
    header.appendChild(heading);
    const subtitle = el("p", "zirc-join-subtitle");
    subtitle.textContent = t("join.subtitle");
    header.appendChild(subtitle);
    const closeBtn = el("button", "zirc-icon-btn zirc-join-close", {
      type: "button",
      "aria-label": t("join.close_aria"),
      title: t("common.close_esc"),
    });
    closeBtn.textContent = "\u00d7";
    closeBtn.addEventListener("click", function () {
      close(true);
    });
    header.appendChild(closeBtn);
    modal.appendChild(header);

    const tabList = el("div", "zirc-join-tabs", {
      role: "tablist",
      "aria-label": t("join.tabs_aria"),
    });
    const tabJoin = el("button", "zirc-join-tab", {
      id: "zirc-join-tab-join",
      type: "button",
      role: "tab",
      "aria-selected": "true",
      "aria-controls": "zirc-join-panel-join",
      tabindex: "0",
    });
    tabJoin.textContent = t("join.tab.join");
    const tabListBtn = el("button", "zirc-join-tab", {
      id: "zirc-join-tab-list",
      type: "button",
      role: "tab",
      "aria-selected": "false",
      "aria-controls": "zirc-join-panel-list",
      tabindex: "-1",
    });
    tabListBtn.textContent = t("join.tab.list");
    tabList.appendChild(tabJoin);
    tabList.appendChild(tabListBtn);
    tabList.addEventListener("keydown", function (event) {
      if (!active || active.state !== state) return;
      const key = event.key;
      if (key !== "ArrowLeft" && key !== "ArrowRight" && key !== "Home" && key !== "End") {
        return;
      }
      if (typeof event.preventDefault === "function") event.preventDefault();
      let next = state.activeTab === "join" ? "list" : "join";
      if (key === "Home") next = "join";
      if (key === "End") next = "list";
      setTab(state, next, true);
    });
    tabJoin.addEventListener("click", function () {
      setTab(state, "join", false);
    });
    tabListBtn.addEventListener("click", function () {
      setTab(state, "list", false);
    });
    state.tabs = [tabJoin, tabListBtn];
    modal.appendChild(tabList);

    // Join panel
    const joinPanel = el("div", "zirc-join-panel", {
      id: "zirc-join-panel-join",
      role: "tabpanel",
      "aria-labelledby": "zirc-join-tab-join",
    });
    const form = el("form", "zirc-join-form", { novalidate: true });
    const channelId = nextId("zirc-join-channel");
    const channelErrId = channelId + "-error";
    const channelField = el("div", "zirc-field is-wide");
    const channelLabel = el("label", "zirc-field-label", { for: channelId });
    channelLabel.textContent = t("join.field.channel_label");
    channelField.appendChild(channelLabel);
    const channelInput = el("input", "zirc-input", {
      id: channelId,
      type: "text",
      placeholder: t("join.field.channel_placeholder"),
      autocomplete: "off",
      spellcheck: "false",
      maxlength: String(CHANNEL_MAX_LEN),
      "aria-describedby": channelId + "-hint " + channelErrId,
    });
    channelField.appendChild(channelInput);
    const channelHint = el("p", "zirc-field-hint", { id: channelId + "-hint" });
    channelHint.textContent = t("join.field.channel_hint");
    channelField.appendChild(channelHint);
    const channelError = el("p", "zirc-field-error", { id: channelErrId, role: "alert" });
    channelError.hidden = true;
    channelField.appendChild(channelError);
    form.appendChild(channelField);

    const keyId = nextId("zirc-join-key");
    const keyErrId = keyId + "-error";
    const keyField = el("div", "zirc-field is-wide");
    const keyLabel = el("label", "zirc-field-label", { for: keyId });
    keyLabel.textContent = t("join.field.key_label");
    keyField.appendChild(keyLabel);
    const keyInput = el("input", "zirc-input", {
      id: keyId,
      type: "password",
      placeholder: t("join.field.key_placeholder"),
      autocomplete: "off",
      spellcheck: "false",
      maxlength: String(KEY_MAX_LEN),
      "aria-describedby": keyId + "-hint " + keyErrId,
    });
    keyField.appendChild(keyInput);
    const keyHint = el("p", "zirc-field-hint", { id: keyId + "-hint" });
    keyHint.textContent = t("join.field.key_hint");
    keyField.appendChild(keyHint);
    const keyError = el("p", "zirc-field-error", { id: keyErrId, role: "alert" });
    keyError.hidden = true;
    keyField.appendChild(keyError);
    form.appendChild(keyField);

    const actions = el("div", "zirc-join-actions");
    const cancelBtn = el("button", "zirc-btn-secondary", { type: "button" });
    cancelBtn.textContent = t("join.cancel");
    cancelBtn.addEventListener("click", function () {
      close(true);
    });
    const submitBtn = el("button", "zirc-btn-primary", { type: "submit" });
    submitBtn.textContent = t("join.submit");
    actions.appendChild(cancelBtn);
    actions.appendChild(submitBtn);
    form.appendChild(actions);
    joinPanel.appendChild(form);

    channelInput.addEventListener("input", function () {
      state.touched.channel = true;
      updateJoinValidation(state);
    });
    keyInput.addEventListener("input", function () {
      state.touched.key = true;
      updateJoinValidation(state);
    });
    keyInput.addEventListener("keydown", function (event) {
      if (event.key === "Enter") {
        event.preventDefault();
        submitForm(state);
      }
    });
    form.addEventListener("submit", function (event) {
      if (typeof event.preventDefault === "function") event.preventDefault();
      submitForm(state);
    });
    modal.appendChild(joinPanel);

    // List panel
    const listPanel = el("div", "zirc-join-panel", {
      id: "zirc-join-panel-list",
      role: "tabpanel",
      "aria-labelledby": "zirc-join-tab-list",
      hidden: true,
    });
    const toolbar = el("div", "zirc-channel-browser-toolbar");
    const filterInput = el("input", "zirc-input zirc-channel-browser-filter", {
      type: "search",
      placeholder: t("join.filter_placeholder"),
      "aria-label": t("join.filter_aria"),
      autocomplete: "off",
      spellcheck: "false",
    });
    const refreshBtn = el("button", "zirc-btn-secondary zirc-channel-browser-refresh", {
      type: "button",
    });
    refreshBtn.textContent = t("join.refresh");
    toolbar.appendChild(filterInput);
    toolbar.appendChild(refreshBtn);
    listPanel.appendChild(toolbar);

    const meta = el("div", "zirc-channel-browser-meta");
    const spinner = el("span", "zirc-channel-browser-spinner", {
      "aria-hidden": "true",
      hidden: true,
    });
    const status = el("span", "zirc-channel-browser-status", {
      role: "status",
      "aria-live": "polite",
    });
    meta.appendChild(spinner);
    meta.appendChild(status);
    listPanel.appendChild(meta);

    const sortBar = el("div", "zirc-channel-browser-sort", {
      role: "group",
      "aria-label": "Sort",
    });
    const sortCols = [
      { key: "index", label: "#" },
      { key: "name", label: "Nazwa" },
      { key: "users", label: "Osoby" },
      { key: "topic", label: "Temat" },
    ];
    const sortButtons = [];
    function updateSortButtons() {
      const activeKey = state.sortKey || "index";
      const activeDir = state.sortDir || "asc";
      for (const item of sortButtons) {
        const isCurrent = item.key === activeKey;
        const arrow = isCurrent ? (activeDir === "desc" ? " ↓" : " ↑") : "";
        item.btn.textContent = item.label + arrow;
        item.btn.setAttribute("aria-pressed", isCurrent ? "true" : "false");
        item.btn.classList.toggle("is-active", isCurrent);
      }
    }
    for (const col of sortCols) {
      const btn = el("button", "zirc-channel-browser-sort-btn", {
        type: "button",
        "data-sort-key": col.key,
      });
      btn.addEventListener("click", function () {
        if (!active || active.state !== state) return;
        if (state.sortKey === col.key) {
          state.sortDir = state.sortDir === "asc" ? "desc" : "asc";
        } else {
          state.sortKey = col.key;
          state.sortDir = col.key === "users" ? "desc" : "asc";
        }
        updateSortButtons();
        renderList(state);
      });
      sortButtons.push({ key: col.key, label: col.label, btn: btn });
      sortBar.appendChild(btn);
    }
    updateSortButtons();
    listPanel.appendChild(sortBar);

    const listHost = el("div", "zirc-channel-browser", {
      role: "listbox",
      "aria-label": t("join.list_aria"),
    });
    listPanel.appendChild(listHost);
    const empty = el("p", "zirc-channel-browser-empty");
    empty.hidden = true;
    listPanel.appendChild(empty);
    const moreBtn = el("button", "zirc-btn-secondary zirc-channel-browser-more", {
      type: "button",
    });
    moreBtn.hidden = true;
    moreBtn.addEventListener("click", function () {
      if (!active || active.state !== state) return;
      state.visibleLimit += LIST_PAGE_SIZE;
      renderList(state);
    });
    listPanel.appendChild(moreBtn);
    modal.appendChild(listPanel);

    filterInput.addEventListener("input", function () {
      state.clientFilter = filterInput.value;
      state.visibleLimit = LIST_PAGE_SIZE;
      renderList(state);
    });
    filterInput.addEventListener("keydown", function (event) {
      if (!active || active.state !== state) return;
      if (event.key === "ArrowDown") {
        if (typeof event.preventDefault === "function") event.preventDefault();
        const rows = visibleRows(state);
        if (rows.length > 0) selectRow(state, rows[0], true);
      } else if (event.key === "Enter") {
        if (typeof event.preventDefault === "function") event.preventDefault();
        requestList(state, filterInput.value);
      }
    });
    refreshBtn.addEventListener("click", function () {
      if (!active || active.state !== state) return;
      requestList(state, filterInput.value);
    });
    listHost.addEventListener("keydown", function (event) {
      if (!active || active.state !== state) return;
      const key = event.key;
      if (key === "ArrowDown" || key === "ArrowUp") {
        if (typeof event.preventDefault === "function") event.preventDefault();
        moveSelection(state, key === "ArrowDown" ? 1 : -1);
      } else if (key === "Home" || key === "End") {
        const rows = visibleRows(state);
        if (rows.length === 0) return;
        if (typeof event.preventDefault === "function") event.preventDefault();
        selectRow(state, key === "Home" ? rows[0] : rows[rows.length - 1], true);
      } else if (key === "Enter" || key === " ") {
        const target = event.target;
        if (target && target.getAttribute) {
          const name = target.getAttribute("data-channel");
          if (name) {
            if (typeof event.preventDefault === "function") event.preventDefault();
            joinEntry(state, name);
          }
        }
      }
    });

    state.root = root;
    state.modal = modal;
    state.tabs = [tabJoin, tabListBtn];
    state.panels = { join: joinPanel, list: listPanel };
    state.channelInput = channelInput;
    state.channelError = channelError;
    state.keyInput = keyInput;
    state.keyError = keyError;
    state.joinForm = form;
    state.filterInput = filterInput;
    state.refreshBtn = refreshBtn;
    state.listHost = listHost;
    state.listStatus = status;
    state.listSpinner = spinner;
    state.listEmpty = empty;
    state.listMore = moreBtn;
    state.heading = heading;
    state.subtitle = subtitle;
    state.closeBtn = closeBtn;
    state.tabList = tabList;
    state.tabJoin = tabJoin;
    state.tabListBtn = tabListBtn;
    state.channelLabel = channelLabel;
    state.channelHint = channelHint;
    state.keyLabel = keyLabel;
    state.keyHint = keyHint;
    state.cancelBtn = cancelBtn;
    state.submitBtn = submitBtn;
    return state;
  }

  function refreshJoinLocale(s) {
    if (!s) return;
    if (s.heading) s.heading.textContent = t("join.title");
    if (s.subtitle) s.subtitle.textContent = t("join.subtitle");
    if (s.closeBtn) {
      s.closeBtn.setAttribute("aria-label", t("join.close_aria"));
      s.closeBtn.title = t("common.close_esc");
    }
    if (s.tabList) s.tabList.setAttribute("aria-label", t("join.tabs_aria"));
    if (s.tabJoin) s.tabJoin.textContent = t("join.tab.join");
    if (s.tabListBtn) s.tabListBtn.textContent = t("join.tab.list");
    if (s.channelLabel) s.channelLabel.textContent = t("join.field.channel_label");
    if (s.channelInput) s.channelInput.placeholder = t("join.field.channel_placeholder");
    if (s.channelHint) s.channelHint.textContent = t("join.field.channel_hint");
    if (s.keyLabel) s.keyLabel.textContent = t("join.field.key_label");
    if (s.keyInput) s.keyInput.placeholder = t("join.field.key_placeholder");
    if (s.keyHint) s.keyHint.textContent = t("join.field.key_hint");
    if (s.cancelBtn) s.cancelBtn.textContent = t("join.cancel");
    if (s.submitBtn) s.submitBtn.textContent = t("join.submit");
    if (s.filterInput) {
      s.filterInput.placeholder = t("join.filter_placeholder");
      s.filterInput.setAttribute("aria-label", t("join.filter_aria"));
    }
    if (s.refreshBtn) s.refreshBtn.textContent = t("join.refresh");
    if (s.listHost) s.listHost.setAttribute("aria-label", t("join.list_aria"));
    updateJoinValidation(s, { force: false });
    renderList(s);
  }

  function submitForm(s) {
    const ok = updateJoinValidation(s, { force: true });
    if (!ok) {
      const firstInvalid = validateChannelName(s.channelInput.value, s.chantypes)
        ? s.channelInput
        : s.keyInput;
      safeFocus(firstInvalid);
      return;
    }
    const name = s.channelInput.value.trim();
    const key = s.keyInput.value.trim();
    const payload = { name: name };
    if (key) payload.key = key;
    if (s.serverId) payload.server_id = s.serverId;
    emit("join_channel", payload);
    announce(t("announce.joining", { name: name }));
    close(true);
  }

  function setTab(s, tab, focusTab) {
    const target = tab === "list" ? "list" : "join";
    s.activeTab = target;
    for (const btn of s.tabs) {
      const isJoin = btn.id === "zirc-join-tab-join";
      const selected = (target === "join" && isJoin) || (target === "list" && !isJoin);
      btn.setAttribute("aria-selected", selected ? "true" : "false");
      btn.setAttribute("tabindex", selected ? "0" : "-1");
      if (selected && focusTab) safeFocus(btn);
    }
    if (s.panels.join) s.panels.join.hidden = target !== "join";
    if (s.panels.list) s.panels.list.hidden = target !== "list";
    if (target === "list" && !s.listRequested) {
      requestList(s, s.filterInput ? s.filterInput.value : "");
    }
  }

  function close(restoreFocus) {
    if (!active) return;
    const session = active;
    active = null;
    const s = session.state;
    clearListTimer(s);
    try {
      if (s.keydownHandler) {
        document.removeEventListener("keydown", s.keydownHandler, true);
      }
      if (s.focusInHandler) {
        document.removeEventListener("focusin", s.focusInHandler, true);
      }
    } catch (_err) {
      // Best-effort listener cleanup.
    }
    if (s.root && s.root.parentNode) {
      s.root.parentNode.removeChild(s.root);
    }
    if (restoreFocus === false) return;
    const previous = s.previousFocus;
    let target = null;
    if (
      previous &&
      previous !== document.body &&
      typeof previous.focus === "function" &&
      (!previous.isConnected || previous.isConnected === true)
    ) {
      target = previous;
    }
    if (!target) {
      for (const id of [s.fallbackFocusId, "btn-empty-join-channel", "btn-server-menu"]) {
        const candidate = document.getElementById(id);
        if (candidate) {
          target = candidate;
          break;
        }
      }
    }
    if (target) safeFocus(target);
  }

  function openJoinDialog(opts) {
    const options = opts && typeof opts === "object" ? opts : {};
    if (active) close(false);
    const state = buildModal(options);
    active = { state: state };
    if (state.filterInput) state.filterInput.value = state.clientFilter;

    state.keydownHandler = function (event) {
      if (!active || active.state !== state) return;
      if (event.key === "Escape" || event.key === "Esc") {
        if (typeof event.preventDefault === "function") event.preventDefault();
        close(true);
        return;
      }
      if (event.key === "Tab") {
        const items = focusableIn(state.modal);
        if (items.length === 0) {
          if (typeof event.preventDefault === "function") event.preventDefault();
          safeFocus(state.modal);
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
    };
    state.focusInHandler = function (event) {
      if (!active || active.state !== state) return;
      const target = event ? event.target : null;
      if (target && (target === state.modal || state.modal.contains(target))) return;
      const items = focusableIn(state.modal);
      if (items.length > 0) safeFocus(items[0]);
      else safeFocus(state.modal);
    };

    document.body.appendChild(state.root);
    try {
      document.addEventListener("keydown", state.keydownHandler, true);
      document.addEventListener("focusin", state.focusInHandler, true);
    } catch (_err) {
      // Listener registration is best-effort in minimal DOM environments.
    }
    state.root.addEventListener("click", function (event) {
      if (event && event.target === state.root) close(true);
    });

    updateJoinValidation(state, { force: false });
    const initialTab = options.tab === "list" ? "list" : "join";
    setTab(state, initialTab, false);
    if (initialTab === "list" && state.filterInput) {
      safeFocus(state.filterInput);
    } else if (state.channelInput) {
      safeFocus(state.channelInput);
    } else {
      safeFocus(state.modal);
    }
  }

  function openBrowse(opts) {
    let options = opts;
    if (typeof opts === "string") options = { filter: opts };
    const base = options && typeof options === "object" ? options : {};
    const merged = Object.assign({}, base, { tab: "list" });
    openJoinDialog(merged);
  }

  function isOpen() {
    return Boolean(active);
  }

  if (typeof document !== "undefined" && typeof document.addEventListener === "function") {
    document.addEventListener("zirc:locale-changed", function () {
      if (active && active.state) refreshJoinLocale(active.state);
    });
  }

  window.zircJoinModal = Object.freeze({
    openJoinDialog: openJoinDialog,
    openBrowse: openBrowse,
    handleResults: handleResults,
    handleListUnavailable: handleListUnavailable,
    isListPending: isListPending,
    close: close,
    isOpen: isOpen,
  });
})();
