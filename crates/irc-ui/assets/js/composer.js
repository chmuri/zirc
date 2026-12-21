"use strict";

/**
 * zirc Composer Controller
 * Pure ES2020+ vanilla JS with strict XSS safety (textContent only).
 */
(() => {

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }
  const MAX_LINES = 6;
  const WARN_LINES = 4;
  const DEFAULT_BYTE_LIMIT = 400;
  const MAX_BYTE_LIMIT = 4096;
  const WARN_BYTE_RATIO = 0.8;
  const TYPING_THROTTLE_MS = 3000;
  const MAX_HISTORY = 50;
  const MAX_TEXTAREA_PX = 160;
  const REPLY_PREVIEW_MAX_CHARS = 80;
  const ENTER_MODE_SEND = "enter-to-send";
  const ENTER_MODE_CTRL_SEND = "ctrl-enter-to-send";
  const LONG_MESSAGE_MODE_AUTO_SPLIT = "auto-split";
  const LONG_MESSAGE_MODE_BLOCK = "block";

  const COMMANDS = [
    "/join",
    "/part",
    "/msg",
    "/query",
    "/me",
    "/nick",
    "/topic",
    "/away",
    "/back",
    "/whois",
    "/kick",
    "/ban",
    "/mode",
    "/list",
    "/notice",
    "/raw",
    "/quote",
    "/quit",
    "/clear",
    "/ignore",
    "/unignore",
    "/help",
  ];

  // Mirrors irc-core::autocomplete::EMOJI_TABLE (kept local for zero-latency
  // completion without a bridge round trip; pure data, no dependencies).
  const EMOJIS = [
    { code: ":smile:", value: "😄" },
    { code: ":grin:", value: "😁" },
    { code: ":joy:", value: "😂" },
    { code: ":wink:", value: "😉" },
    { code: ":heart:", value: "❤️" },
    { code: ":thumbsup:", value: "👍" },
    { code: ":thumbsdown:", value: "👎" },
    { code: ":ok_hand:", value: "👌" },
    { code: ":clap:", value: "👏" },
    { code: ":fire:", value: "🔥" },
    { code: ":rocket:", value: "🚀" },
    { code: ":tada:", value: "🎉" },
    { code: ":wave:", value: "👋" },
    { code: ":thinking:", value: "🤔" },
    { code: ":eyes:", value: "👀" },
    { code: ":check:", value: "✅" },
    { code: ":x:", value: "❌" },
    { code: ":warning:", value: "⚠️" },
    { code: ":star:", value: "⭐" },
    { code: ":sparkles:", value: "✨" },
    { code: ":bug:", value: "🐛" },
    { code: ":coffee:", value: "☕" },
    { code: ":crab:", value: "🦀" },
    { code: ":penguin:", value: "🐧" },
    { code: ":lock:", value: "🔒" },
  ];

  const COMMAND_ENTRIES = COMMANDS.map(function (cmd) {
    const search = cmd.slice(1).toLowerCase();
    return { name: cmd, search: search, lower: search, recent: -1 };
  });

  const EMOJI_ENTRIES = EMOJIS.map(function (emoji) {
    const search = emoji.code.slice(1, -1).toLowerCase();
    return {
      name: emoji.code,
      value: emoji.value,
      search: search,
      lower: search,
      recent: -1,
    };
  });

  const encoder = new TextEncoder();

  const DRAFT_MAX_BYTES = 400;
  const DRAFT_MAX_COUNT = 64;
  const DRAFT_TOTAL_MAX_BYTES = 24 * 1024;
  const DRAFT_EMIT_DEBOUNCE_MS = 1000;
  const DRAFT_KEY_RE = /^[0-9]{1,10}:[0-9]{1,20}$/;

  const state = {
    replyTo: null,
    histories: new Map(),
    historyIndex: -1,
    historyPrefix: null,
    historyDraft: "",
    lastTypingSentAt: 0,
    acItems: [],
    acIndex: -1,
    acTriggerStart: 0,
    acTriggerEnd: 0,
    nicks: [],
    channels: [],
    recentNicks: [],
    nickEntries: [],
    channelEntries: [],
    tabCycle: null,
    enterMode: ENTER_MODE_SEND,
    longMessageMode: LONG_MESSAGE_MODE_AUTO_SPLIT,
    byteLimit: DEFAULT_BYTE_LIMIT,
    conversationKey: null,
    drafts: new Map(),
  };

  const els = {};
  let draftEmitTimer = null;
  let pendingDraftEmit = null;
  let suppressDraftEmit = false;

  function emit(type, payload = {}) {
    const detail = { type, payload };
    document.dispatchEvent(new CustomEvent("zirc:bridge-out", { detail }));
    if (typeof window.zircBridgeSend === "function") {
      window.zircBridgeSend(detail);
    }
  }

  function sanitizePlainText(text) {
    // Strip ASCII control characters except tab and newline.
    return String(text || "").replace(/[\u0000-\u0008\u000B\u000C\u000E-\u001F\u007F]/g, "");
  }

  function utf8Length(text) {
    return encoder.encode(text).length;
  }

  function truncateUtf8(text, maxBytes) {
    if (utf8Length(text) <= maxBytes) return text;
    let out = "";
    let bytes = 0;
    for (const ch of text) {
      const size = utf8Length(ch);
      if (bytes + size > maxBytes) break;
      out += ch;
      bytes += size;
    }
    return out;
  }

  // Mirrors irc-store::draft_is_sensitive (TASK-09.03): slash commands that may
  // carry credentials are never persisted as drafts.
  function isSensitiveDraft(text) {
    const trimmed = String(text || "").trimStart();
    if (trimmed.charAt(0) !== "/") return false;
    const tokens = trimmed.slice(1).split(/\s+/).filter(Boolean);
    if (tokens.length === 0) return false;
    const command = tokens[0].toLowerCase();
    const args = tokens.slice(1).map(function (token) {
      return token.toLowerCase();
    });
    const sensitiveCommands = [
      "raw",
      "quote",
      "pass",
      "sasl",
      "auth",
      "authenticate",
      "oper",
      "ns",
      "nickserv",
      "identify",
      "ghost",
      "register",
      "release",
      "recover",
      "setname",
    ];
    if (sensitiveCommands.indexOf(command) >= 0) return true;
    if (command === "msg" || command === "query" || command === "notice") {
      const target = args[0] || "";
      if (
        ["nickserv", "chanserv", "operserv", "hostserv", "memoserv"].indexOf(target) >= 0
      ) {
        return true;
      }
    }
    if (command === "join" && args.length > 1) return true;
    return args.some(function (token) {
      return (
        ["pass", "passwd", "password", "identify", "authenticate", "sasl"].indexOf(token) >= 0
      );
    });
  }

  function sanitizeDraft(text) {
    const raw = String(text === undefined || text === null ? "" : text);
    if (isSensitiveDraft(raw)) return "";
    const normalized = raw.replace(/\r\n?/g, "\n");
    const cleaned = sanitizePlainText(normalized);
    const truncated = truncateUtf8(cleaned, DRAFT_MAX_BYTES).replace(/\s+$/, "");
    return truncated;
  }

  function emitDraftNow(key, text) {
    if (suppressDraftEmit) return;
    if (pendingDraftEmit && pendingDraftEmit.key === key) pendingDraftEmit = null;
    if (draftEmitTimer !== null && (!pendingDraftEmit || pendingDraftEmit.key === key)) {
      clearTimeout(draftEmitTimer);
      draftEmitTimer = null;
    }
    if (!key) return;
    emit("draft_changed", { conversation: String(key), text: String(text || "") });
  }

  function queueDraftEmit(key, text) {
    if (suppressDraftEmit || !key) return;
    pendingDraftEmit = { key: String(key), text: String(text || "") };
    if (draftEmitTimer !== null) clearTimeout(draftEmitTimer);
    draftEmitTimer = setTimeout(function () {
      draftEmitTimer = null;
      const pending = pendingDraftEmit;
      pendingDraftEmit = null;
      if (!pending) return;
      emit("draft_changed", { conversation: pending.key, text: pending.text });
    }, DRAFT_EMIT_DEBOUNCE_MS);
  }

  function flushDraftChanges() {
    if (draftEmitTimer !== null) {
      clearTimeout(draftEmitTimer);
      draftEmitTimer = null;
    }
    const pending = pendingDraftEmit;
    pendingDraftEmit = null;
    if (pending && !suppressDraftEmit) {
      emit("draft_changed", { conversation: pending.key, text: pending.text });
    }
  }

  function importDrafts(map) {
    if (!map || typeof map !== "object" || Array.isArray(map)) return 0;
    state.drafts.clear();
    let count = 0;
    let totalBytes = 0;
    const keys = Object.keys(map).sort((a, b) => a.localeCompare(b));
    for (let i = 0; i < keys.length; i += 1) {
      if (count >= DRAFT_MAX_COUNT) break;
      const key = keys[i];
      if (!DRAFT_KEY_RE.test(key)) continue;
      const raw = map[key];
      if (typeof raw !== "string") continue;
      const clean = sanitizeDraft(raw);
      if (clean.length === 0) continue;
      const bytes = utf8Length(clean);
      if (totalBytes + bytes > DRAFT_TOTAL_MAX_BYTES) continue;
      state.drafts.set(key, clean);
      totalBytes += bytes;
      count += 1;
    }
    return count;
  }

  function exportDrafts() {
    const out = {};
    state.drafts.forEach(function (value, key) {
      out[key] = value;
    });
    if (state.conversationKey !== null && els.input) {
      const current = sanitizeDraft(els.input.value);
      if (current.length > 0) out[state.conversationKey] = current;
      else delete out[state.conversationKey];
    }
    return out;
  }

  function normalizeEnterMode(mode) {
    if (typeof mode !== "string") return null;
    const normalized = mode.trim().toLowerCase();
    if (normalized === ENTER_MODE_CTRL_SEND) return ENTER_MODE_CTRL_SEND;
    if (normalized === ENTER_MODE_SEND) return ENTER_MODE_SEND;
    return null;
  }

  function setEnterMode(mode) {
    const normalized = normalizeEnterMode(mode);
    if (normalized) state.enterMode = normalized;
    return state.enterMode;
  }

  function getEnterMode() {
    return state.enterMode;
  }

  function normalizeLongMessageMode(mode) {
    if (typeof mode !== "string") return null;
    const normalized = mode.trim().toLowerCase();
    if (normalized === LONG_MESSAGE_MODE_BLOCK) return LONG_MESSAGE_MODE_BLOCK;
    if (normalized === LONG_MESSAGE_MODE_AUTO_SPLIT) return LONG_MESSAGE_MODE_AUTO_SPLIT;
    return null;
  }

  function setLongMessageMode(mode) {
    const normalized = normalizeLongMessageMode(mode);
    if (normalized) state.longMessageMode = normalized;
    updateMetrics();
    return state.longMessageMode;
  }

  function getLongMessageMode() {
    return state.longMessageMode;
  }

  function normalizeByteLimit(value) {
    const num = typeof value === "number" ? value : Number.parseInt(value, 10);
    if (!Number.isFinite(num)) return null;
    const floored = Math.floor(num);
    if (floored < 1) return null;
    return Math.min(floored, MAX_BYTE_LIMIT);
  }

  function setByteLimit(limitOrMap) {
    // Accepts either a number for the active network or a simple map with a
    // `default` key (per-network values are selected by app.js).
    const direct = normalizeByteLimit(limitOrMap);
    if (direct !== null) {
      state.byteLimit = direct;
    } else if (limitOrMap && typeof limitOrMap === "object") {
      const fallback = normalizeByteLimit(limitOrMap.default);
      state.byteLimit = fallback === null ? DEFAULT_BYTE_LIMIT : fallback;
    }
    updateMetrics();
    return state.byteLimit;
  }

  function getByteLimit() {
    return state.byteLimit;
  }

  // Splits a line into grapheme-ish clusters so ZWJ emoji and combining marks
  // are never estimated as separate parts. This is an informational estimate
  // that mirrors irc-proto::split_privmsg; the engine performs the wire split.
  function graphemeClusters(line) {
    const clusters = [];
    let current = "";
    let joinNext = false;
    for (const ch of line) {
      const cp = ch.codePointAt(0);
      const combining =
        (cp >= 0x0300 && cp <= 0x036f) ||
        (cp >= 0x1ab0 && cp <= 0x1aff) ||
        (cp >= 0x1dc0 && cp <= 0x1dff) ||
        (cp >= 0x20d0 && cp <= 0x20ff) ||
        (cp >= 0xfe20 && cp <= 0xfe2f);
      const variationSelector = cp === 0xfe0e || cp === 0xfe0f;
      if (!current) {
        current = ch;
        joinNext = cp === 0x200d;
        continue;
      }
      if (joinNext || cp === 0x200d || combining || variationSelector) {
        current += ch;
        joinNext = cp === 0x200d;
      } else {
        clusters.push(current);
        current = ch;
        joinNext = cp === 0x200d;
      }
    }
    if (current) clusters.push(current);
    return clusters;
  }

  function estimateLineParts(line, limit) {
    const clusters = graphemeClusters(line);
    if (clusters.length === 0) return 0;
    let parts = 0;
    let index = 0;
    while (index < clusters.length) {
      let bytes = 0;
      let end = index;
      let lastSpace = -1;
      while (end < clusters.length) {
        const clusterBytes = utf8Length(clusters[end]);
        if (bytes + clusterBytes > limit && end > index) break;
        bytes += clusterBytes;
        if (clusters[end] === " ") lastSpace = end;
        end += 1;
      }
      if (end === index) end = index + 1;
      let cut = end;
      if (end < clusters.length && lastSpace > index) cut = lastSpace;
      parts += 1;
      index = cut;
      while (index < clusters.length && clusters[index] === " ") index += 1;
    }
    return Math.max(parts, 1);
  }

  function estimateSplitParts(text, limit) {
    if (!text) return 1;
    let parts = 0;
    for (const line of text.split("\n")) {
      if (line.length === 0) continue;
      parts += estimateLineParts(line, limit);
    }
    return Math.max(parts, 1);
  }

  function resizeInput() {
    const input = els.input;
    if (!input) return;

    // Measure only after the value changed; reset to "auto" first so the
    // textarea can shrink as well as grow. Clamp at the visual maximum and
    // switch to an inner scrollbar instead of growing further.
    if (input.style) input.style.height = "auto";
    const measured = typeof input.scrollHeight === "number" ? input.scrollHeight : 0;

    if (measured > 0) {
      const nextHeight = Math.min(measured, MAX_TEXTAREA_PX);
      if (input.style) {
        input.style.height = `${nextHeight}px`;
        input.style.overflowY = measured > MAX_TEXTAREA_PX ? "auto" : "hidden";
      }
      input.rows = 1;
      return;
    }

    // Fallback for headless/stub DOMs without layout metrics.
    const lines = String(input.value || "").split("\n").length;
    if (input.style) {
      input.style.height = "";
      input.style.overflowY = lines > MAX_LINES ? "auto" : "hidden";
    }
    input.rows = Math.min(Math.max(lines, 1), MAX_LINES);
  }

  function updateSendButtonState() {
    const btn = els.sendBtn;
    if (!btn) return;
    const input = els.input;
    const raw = input ? input.value : "";
    const clean = sanitizePlainText(raw);
    const empty = clean.trim().length === 0;
    const overLimit =
      state.longMessageMode === LONG_MESSAGE_MODE_BLOCK &&
      utf8Length(raw) > state.byteLimit;
    if (empty) btn.setAttribute("data-empty", "true");
    else btn.removeAttribute("data-empty");
    if (overLimit) btn.setAttribute("data-over-limit", "true");
    else btn.removeAttribute("data-over-limit");
  }

  function updateMetrics() {
    const input = els.input;
    if (!input) return;

    const value = input.value;
    const bytes = utf8Length(value);
    const lines = value.split("\n").length;
    const limit = state.byteLimit;
    const isBlock = state.longMessageMode === LONG_MESSAGE_MODE_BLOCK;
    const overLimit = bytes > limit;
    const warnThreshold = Math.ceil(limit * WARN_BYTE_RATIO);
    const warn = bytes >= warnThreshold && !overLimit;
    const parts = overLimit && !isBlock ? estimateSplitParts(value, limit) : 1;

    resizeInput();

    if (els.byteCounter) {
      els.byteCounter.textContent =
        overLimit && !isBlock && parts > 1
          ? t("composer.byte_counter_split", { bytes: bytes, limit: limit, count: parts })
          : t("composer.byte_counter", { bytes: bytes, limit: limit });
      els.byteCounter.classList.toggle("is-warn", warn);
      els.byteCounter.classList.toggle("is-over-limit", overLimit);
    }

    if (els.warning) {
      const warnings = [];
      if (lines > WARN_LINES) {
        warnings.push(t("composer.warning.long", { count: lines }));
      }
      if (overLimit) {
        if (isBlock) {
          warnings.push(t("composer.warning.too_long", { bytes: bytes, limit: limit }));
        } else {
          warnings.push(t("composer.warning.split", { count: parts }));
        }
      }
      if (warnings.length > 0) {
        els.warning.textContent = warnings.join(" · ");
        els.warning.hidden = false;
      } else {
        els.warning.textContent = "";
        els.warning.hidden = true;
      }
      els.warning.classList.toggle("is-over-limit", overLimit);
    }

    updateSendButtonState();
  }

  function buildReplyPreview(text) {
    const clean = sanitizePlainText(text || "")
      .replace(/\s+/g, " ")
      .trim();
    if (clean.length <= REPLY_PREVIEW_MAX_CHARS) return clean;
    return clean.slice(0, REPLY_PREVIEW_MAX_CHARS - 1).trimEnd() + "…";
  }

  function setReply(reply) {
    state.replyTo = reply && typeof reply === "object" ? reply : null;
    if (!els.replyBar) return;
    if (!state.replyTo) {
      els.replyBar.hidden = true;
      if (els.replyNick) els.replyNick.textContent = "";
      if (els.replyPreview) {
        els.replyPreview.textContent = "";
        els.replyPreview.removeAttribute("title");
      }
      return;
    }
    els.replyBar.hidden = false;
    if (els.replyNick) {
      els.replyNick.textContent = sanitizePlainText(state.replyTo.nick || "").slice(0, 64);
    }
    const rawPreview =
      typeof state.replyTo.text === "string"
        ? state.replyTo.text
        : typeof state.replyTo.preview === "string"
          ? state.replyTo.preview
          : "";
    const preview = buildReplyPreview(rawPreview);
    if (els.replyPreview) {
      els.replyPreview.textContent = preview;
      if (preview) els.replyPreview.setAttribute("title", preview);
      else els.replyPreview.removeAttribute("title");
    }
    els.input?.focus();
  }

  function resolveDraftKey(key) {
    if (key === undefined || key === null || key === "") return state.conversationKey;
    return String(key);
  }

  function currentDraftText() {
    return els.input ? els.input.value : "";
  }

  function saveDraft(key) {
    const resolved = resolveDraftKey(key);
    if (!resolved) return "";
    let text;
    if (resolved === state.conversationKey) {
      // While browsing history the input holds a recalled entry; the saved
      // draft stays the text that was in the field before navigation began.
      const raw = state.historyIndex >= 0 ? state.historyDraft : currentDraftText();
      const clean = raw.trim().length === 0 ? "" : sanitizeDraft(raw);
      text = clean;
      if (text.length === 0) state.drafts.delete(resolved);
      else state.drafts.set(resolved, text);
      if (raw.trim().length > 0 && clean.length === 0) {
        // Sensitive or oversized-control draft: drop it and notify storage.
        queueDraftEmit(resolved, "");
      } else {
        queueDraftEmit(resolved, text);
      }
    } else {
      text = state.drafts.get(resolved) || "";
    }
    return text.trim().length === 0 ? "" : text;
  }

  function restoreDraft(key) {
    const resolved = resolveDraftKey(key);
    const input = els.input;
    if (!input) return;
    const draft = resolved && state.drafts.has(resolved) ? state.drafts.get(resolved) : "";
    input.value = typeof draft === "string" ? draft : "";
    closeAutocomplete();
    resetHistoryNavigation();
    updateMetrics();
    updateAutocomplete();
  }

  function currentHistoryKey() {
    return state.conversationKey === null ? "" : state.conversationKey;
  }

  function resolveHistoryKey(key) {
    if (key === undefined || key === null) return currentHistoryKey();
    return String(key);
  }

  function currentHistory() {
    const key = currentHistoryKey();
    let list = state.histories.get(key);
    if (!list) {
      list = [];
      state.histories.set(key, list);
    }
    return list;
  }

  function getHistory(key) {
    const list = state.histories.get(resolveHistoryKey(key));
    return list ? list.slice() : [];
  }

  function clearHistory(key) {
    const resolved = resolveHistoryKey(key);
    state.histories.delete(resolved);
    if (resolved === currentHistoryKey()) resetHistoryNavigation();
  }

  function resetHistoryNavigation() {
    state.historyIndex = -1;
    state.historyPrefix = null;
    state.historyDraft = "";
  }

  function placeCaretAtEnd(input) {
    if (!input || typeof input.setSelectionRange !== "function") return;
    const end = String(input.value || "").length;
    input.setSelectionRange(end, end);
  }

  function historyEntryMatches(entry, prefix) {
    // Prefix matching is intentionally case-sensitive and anchored at the
    // start of the stored entry (standard IRC recall semantics).
    return prefix === null || entry.startsWith(prefix);
  }

  function navigateHistory(backward, input) {
    if (!input) return false;
    const history = currentHistory();
    if (history.length === 0) return false;
    const browsing = state.historyIndex >= 0;

    if (backward) {
      if (!browsing) {
        const value = String(input.value || "");
        if (value.length > 0) {
          const start = input.selectionStart ?? 0;
          const end = input.selectionEnd ?? start;
          if (start !== 0 || end !== 0) return false;
          state.historyPrefix = value;
        } else {
          state.historyPrefix = null;
        }
        state.historyDraft = value;
        let index = history.length - 1;
        while (index >= 0 && !historyEntryMatches(history[index], state.historyPrefix)) {
          index -= 1;
        }
        if (index < 0) {
          resetHistoryNavigation();
          return false;
        }
        state.historyIndex = index;
      } else {
        let index = state.historyIndex - 1;
        while (index >= 0 && !historyEntryMatches(history[index], state.historyPrefix)) {
          index -= 1;
        }
        if (index >= 0) state.historyIndex = index;
        // At the oldest entry the selection stays pinned (no wrap-around).
      }
      input.value = history[state.historyIndex];
      placeCaretAtEnd(input);
    } else {
      if (!browsing) return false;
      let index = state.historyIndex + 1;
      while (index < history.length && !historyEntryMatches(history[index], state.historyPrefix)) {
        index += 1;
      }
      if (index < history.length) {
        state.historyIndex = index;
        input.value = history[index];
      } else {
        // Past the newest entry: restore the pre-navigation draft verbatim.
        const draft = state.historyDraft;
        resetHistoryNavigation();
        input.value = draft;
      }
      placeCaretAtEnd(input);
    }

    state.tabCycle = null;
    updateMetrics();
    updateAutocomplete();
    return true;
  }

  function exitHistoryBrowsing() {
    if (state.historyIndex < 0) return false;
    const draft = state.historyDraft;
    resetHistoryNavigation();
    const input = els.input;
    if (input) {
      input.value = draft;
      placeCaretAtEnd(input);
      state.tabCycle = null;
      updateMetrics();
      updateAutocomplete();
    }
    return true;
  }

  function setConversation(key) {
    const nextKey = key === undefined || key === null || key === "" ? null : String(key);
    if (nextKey === state.conversationKey) return state.conversationKey;
    if (state.conversationKey !== null) saveDraft(state.conversationKey);
    state.conversationKey = nextKey;
    restoreDraft(nextKey);
    return state.conversationKey;
  }

  function getConversation() {
    return state.conversationKey;
  }

  function getDraft(key) {
    const resolved = resolveDraftKey(key);
    if (!resolved) return "";
    if (resolved === state.conversationKey && els.input) {
      const value = els.input.value;
      return value.trim().length === 0 ? "" : value;
    }
    const stored = state.drafts.get(resolved);
    return typeof stored === "string" ? stored : "";
  }

  function rebuildNickEntries() {
    const recentIndex = new Map();
    if (Array.isArray(state.recentNicks)) {
      for (let i = 0; i < state.recentNicks.length; i += 1) {
        const recent = state.recentNicks[i];
        if (typeof recent !== "string" || recent.length === 0) continue;
        const key = recent.toLowerCase();
        if (!recentIndex.has(key)) recentIndex.set(key, i);
      }
    }
    const seen = new Set();
    const entries = [];
    if (Array.isArray(state.nicks)) {
      for (let i = 0; i < state.nicks.length; i += 1) {
        const raw = state.nicks[i];
        if (typeof raw !== "string") continue;
        const name = raw.trim();
        if (name.length === 0) continue;
        const lower = name.toLowerCase();
        if (seen.has(lower)) continue;
        seen.add(lower);
        const recent = recentIndex.has(lower) ? recentIndex.get(lower) : -1;
        entries.push({ name: name, search: lower, lower: lower, recent: recent });
      }
    }
    state.nickEntries = entries;
  }

  function rebuildChannelEntries() {
    const seen = new Set();
    const entries = [];
    if (Array.isArray(state.channels)) {
      for (let i = 0; i < state.channels.length; i += 1) {
        const raw = state.channels[i];
        if (typeof raw !== "string") continue;
        const name = raw.trim();
        if (name.length === 0) continue;
        const lower = name.toLowerCase();
        if (seen.has(lower)) continue;
        seen.add(lower);
        const search = lower.charCodeAt(0) === 35 ? lower.slice(1) : lower;
        entries.push({ name: name, search: search, lower: search, recent: -1 });
      }
    }
    entries.sort(function (a, b) {
      if (a.lower === b.lower) return 0;
      return a.lower < b.lower ? -1 : 1;
    });
    state.channelEntries = entries;
  }

  function isWordStartBoundary(code) {
    return (
      code === 32 ||
      code === 45 ||
      code === 46 ||
      code === 40 ||
      code === 41 ||
      code === 91 ||
      code === 93 ||
      code === 95 ||
      code === 123 ||
      code === 125 ||
      code === 124 ||
      code === 94
    );
  }

  // Simple case-insensitive fuzzy score:
  // prefix > substring at word start > substring anywhere > ordered subsequence.
  // Higher score wins; recent speakers get a bounded bonus inside each tier.
  function fuzzyScore(text, query, recent) {
    const qlen = query.length;
    let tier;
    if (qlen === 0) {
      tier = 50000;
    } else if (text.startsWith(query)) {
      tier = 100000 - (text.length - qlen);
    } else {
      let first = -1;
      let wordStart = -1;
      let from = 0;
      while (from <= text.length - qlen) {
        const pos = text.indexOf(query, from);
        if (pos < 0) break;
        if (first < 0) first = pos;
        if (pos > 0 && isWordStartBoundary(text.charCodeAt(pos - 1))) {
          wordStart = pos;
          break;
        }
        from = pos + 1;
      }
      if (wordStart >= 0) {
        tier = 20000 - wordStart * 20 - (text.length - qlen);
      } else if (first >= 0) {
        tier = 5000 - first * 20 - (text.length - qlen);
      } else {
        let ti = 0;
        let qi = 0;
        let last = -1;
        let gap = 0;
        while (ti < text.length && qi < qlen) {
          if (text.charCodeAt(ti) === query.charCodeAt(qi)) {
            if (last >= 0) gap += ti - last - 1;
            last = ti;
            qi += 1;
          }
          ti += 1;
        }
        if (qi < qlen) return -1;
        tier = 1000 - last - gap * 2;
        if (tier < 0) tier = 0;
      }
    }
    if (recent >= 0 && recent < 200) {
      tier += 900 - recent * 5;
    }
    return tier;
  }

  function compareRanked(a, b) {
    if (b.score !== a.score) return b.score - a.score;
    if (a.recent !== b.recent) return a.recent - b.recent;
    if (a.sortKey !== b.sortKey) return a.sortKey < b.sortKey ? -1 : 1;
    if (a.insert !== b.insert) return a.insert < b.insert ? -1 : 1;
    return 0;
  }

  function makeRankedItem(trigger, entry, score) {
    if (trigger === "@") {
      return {
        label: `@${entry.name}`,
        insert: entry.name,
        score: score,
        recent: entry.recent,
        sortKey: entry.lower,
      };
    }
    if (trigger === "#") {
      return {
        label: entry.name,
        insert: entry.name,
        score: score,
        recent: entry.recent,
        sortKey: entry.lower,
      };
    }
    if (trigger === "/") {
      return {
        label: entry.name,
        insert: entry.name,
        score: score,
        recent: entry.recent,
        sortKey: entry.lower,
      };
    }
    return {
      label: `${entry.value} ${entry.name}`,
      insert: entry.value,
      score: score,
      recent: entry.recent,
      sortKey: entry.lower,
    };
  }

  function rankCandidates(trigger, queryRaw, limit) {
    const query = String(queryRaw || "").toLowerCase();
    let entries;
    if (trigger === "@") entries = state.nickEntries;
    else if (trigger === "#") entries = state.channelEntries;
    else if (trigger === "/") entries = COMMAND_ENTRIES;
    else if (trigger === ":") entries = EMOJI_ENTRIES;
    else return [];

    const capped = limit > 0;
    const results = [];
    for (let i = 0; i < entries.length; i += 1) {
      const entry = entries[i];
      const score = fuzzyScore(entry.search, query, entry.recent);
      if (score < 0) continue;
      if (capped && results.length >= limit) {
        const worst = results[results.length - 1];
        if (score < worst.score) continue;
        if (score === worst.score) {
          if (entry.recent > worst.recent) continue;
          if (entry.recent === worst.recent && entry.lower >= worst.sortKey) continue;
        }
      }
      const item = makeRankedItem(trigger, entry, score);
      if (!capped) {
        results.push(item);
        continue;
      }
      let pos = results.length;
      while (pos > 0 && compareRanked(item, results[pos - 1]) < 0) pos -= 1;
      results.splice(pos, 0, item);
      if (results.length > limit) results.pop();
    }
    if (!capped) results.sort(compareRanked);
    return results;
  }

  function closeAutocomplete() {
    state.acItems = [];
    state.acIndex = -1;
    state.tabCycle = null;
    if (els.popup) {
      els.popup.hidden = true;
      els.popup.replaceChildren();
    }
    els.input?.removeAttribute("aria-activedescendant");
  }

  function renderAutocomplete() {
    if (!els.popup || state.acItems.length === 0) {
      closeAutocomplete();
      return;
    }
    els.popup.replaceChildren();
    state.acItems.forEach((item, idx) => {
      const option = document.createElement("div");
      option.id = `ac-option-${idx}`;
      option.className = `zirc-autocomplete-item${idx === state.acIndex ? " is-active" : ""}`;
      option.setAttribute("role", "option");
      option.setAttribute("aria-selected", idx === state.acIndex ? "true" : "false");
      option.textContent = item.label;
      option.addEventListener("mousedown", (e) => {
        e.preventDefault();
        applyAutocomplete(idx);
      });
      els.popup.appendChild(option);
    });
    els.popup.hidden = false;
    if (state.acIndex >= 0 && els.input) {
      els.input.setAttribute("aria-activedescendant", `ac-option-${state.acIndex}`);
    }
    const active = els.popup.children[state.acIndex];
    if (active && typeof active.scrollIntoView === "function" && state.acIndex > 0) {
      active.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
  }

  function detectAutocompleteToken(before) {
    const match = before.match(/(?:^|\s)([@#/:][^\s]*)$/);
    if (!match) return null;
    const token = match[1];
    return {
      token: token,
      trigger: token[0],
      query: token.slice(1),
      start: before.length - token.length,
      end: before.length,
    };
  }

  function updateAutocomplete() {
    const input = els.input;
    if (!input) return;
    const caret = input.selectionStart ?? input.value.length;
    const before = input.value.slice(0, caret);

    const detected = detectAutocompleteToken(before);
    if (!detected) {
      closeAutocomplete();
      return;
    }
    const trigger = detected.trigger;
    if (trigger === "/" && detected.start !== 0) {
      closeAutocomplete();
      return;
    }
    state.acTriggerStart = detected.start;
    state.acTriggerEnd = detected.end;

    let query = detected.query;
    if (trigger === ":" && query.endsWith(":")) {
      // Allow completing a fully typed `:shortcode:` token.
      query = query.slice(0, -1);
    }
    const candidates = rankCandidates(trigger, query, 8);
    if (candidates.length === 0) {
      closeAutocomplete();
      return;
    }

    state.acItems = candidates;
    state.acIndex = 0;
    renderAutocomplete();
  }

  function applyAutocomplete(index) {
    const item = state.acItems[index];
    const input = els.input;
    if (!item || !input) return;

    const triggerStart = state.acTriggerStart;
    const triggerEnd = state.acTriggerEnd;
    const triggerChar = input.value.charAt(triggerStart);
    let cycleCandidates = null;
    let cycleIndex = -1;

    if (triggerChar === "@") {
      const query = input.value.slice(triggerStart + 1, triggerEnd);
      const ranked = rankCandidates("@", query, 0);
      if (ranked.length > 0) {
        cycleCandidates = ranked.map(function (entry) {
          return { label: entry.label, insert: entry.insert };
        });
        for (let i = 0; i < cycleCandidates.length; i += 1) {
          if (cycleCandidates[i].insert === item.insert) {
            cycleIndex = i;
            break;
          }
        }
        if (cycleIndex < 0) cycleIndex = 0;
      }
    }

    resetHistoryNavigation();
    const before = input.value.slice(0, triggerStart);
    const after = input.value.slice(triggerEnd);
    const suffix = after.startsWith(" ") ? "" : " ";
    const nextValue = `${before}${item.insert}${suffix}${after}`;
    input.value = nextValue;
    const newCaret = before.length + item.insert.length + suffix.length;
    input.setSelectionRange(newCaret, newCaret);

    closeAutocomplete();
    if (triggerChar === "@" && cycleCandidates && cycleCandidates.length > 0) {
      const tokenStart = before.length;
      const insertEnd = tokenStart + item.insert.length;
      state.tabCycle = {
        tokenStart: tokenStart,
        insertEnd: insertEnd,
        tokenEnd: newCaret,
        suffix: suffix,
        candidates: cycleCandidates,
        index: cycleIndex,
      };
    }
    updateMetrics();
    if (state.conversationKey !== null) saveDraft(state.conversationKey);
    input.focus();
  }

  function detectTabNickToken(input) {
    const value = input.value;
    const caret = input.selectionStart ?? value.length;
    if (caret !== (input.selectionEnd ?? caret)) return null;
    const before = value.slice(0, caret);
    if (before.length === 0) return null;
    let start = before.length;
    while (start > 0 && !/\s/.test(before.charAt(start - 1))) start -= 1;
    if (start === before.length) return null;
    let token = before.slice(start);
    if (token.charAt(0) === "@") token = token.slice(1);
    if (token.length === 0) return null;
    if (/[@#/:]/.test(token)) return null;
    return { start: start, query: token, caret: caret };
  }

  function applyTabCycle(input, backward) {
    const cycle = state.tabCycle;
    if (!cycle || !Array.isArray(cycle.candidates) || cycle.candidates.length === 0) {
      return false;
    }
    const value = input.value;
    const caret = input.selectionStart ?? value.length;
    if (caret !== cycle.tokenEnd || (input.selectionEnd ?? caret) !== caret) return false;
    const current = cycle.candidates[cycle.index];
    if (!current || value.slice(cycle.tokenStart, cycle.insertEnd) !== current.insert) {
      return false;
    }
    const count = cycle.candidates.length;
    const nextIndex = (cycle.index + (backward ? -1 : 1) + count) % count;
    const next = cycle.candidates[nextIndex];
    const replacement = next.insert + cycle.suffix;
    const nextValue =
      value.slice(0, cycle.tokenStart) + replacement + value.slice(cycle.tokenEnd);
    const nextInsertEnd = cycle.tokenStart + next.insert.length;
    const nextTokenEnd = nextInsertEnd + cycle.suffix.length;
    resetHistoryNavigation();
    input.value = nextValue;
    input.setSelectionRange(nextTokenEnd, nextTokenEnd);
    cycle.index = nextIndex;
    cycle.insertEnd = nextInsertEnd;
    cycle.tokenEnd = nextTokenEnd;
    updateMetrics();
    if (state.conversationKey !== null) saveDraft(state.conversationKey);
    return true;
  }

  function startTabCycle(input, backward) {
    const token = detectTabNickToken(input);
    if (!token) return false;
    const ranked = rankCandidates("@", token.query, 0);
    if (ranked.length === 0) return false;
    const candidates = ranked.map(function (entry) {
      return { label: entry.label, insert: entry.insert };
    });
    const index = backward ? candidates.length - 1 : 0;
    const chosen = candidates[index];
    const before = input.value.slice(0, token.start);
    const after = input.value.slice(token.caret);
    const suffix = after.startsWith(" ") ? "" : " ";
    const tokenStart = before.length;
    const insertEnd = tokenStart + chosen.insert.length;
    const tokenEnd = insertEnd + suffix.length;
    resetHistoryNavigation();
    input.value = `${before}${chosen.insert}${suffix}${after}`;
    input.setSelectionRange(tokenEnd, tokenEnd);
    closeAutocomplete();
    state.tabCycle = {
      tokenStart: tokenStart,
      insertEnd: insertEnd,
      tokenEnd: tokenEnd,
      suffix: suffix,
      candidates: candidates,
      index: index,
    };
    updateMetrics();
    if (state.conversationKey !== null) saveDraft(state.conversationKey);
    return true;
  }

  function handleTabCompletion(backward) {
    const input = els.input;
    if (!input) return false;
    if (applyTabCycle(input, backward)) return true;
    return startTabCycle(input, backward);
  }

  function maybeSendTyping() {
    const now = Date.now();
    if (now - state.lastTypingSentAt < TYPING_THROTTLE_MS) return;
    state.lastTypingSentAt = now;
    emit("typing", { active: true });
  }

  function isSendBlocked() {
    const btn = els.sendBtn;
    if (!btn) return false;
    if (btn.disabled === true) return true;
    return btn.getAttribute("aria-disabled") === "true";
  }

  function sendCurrentMessage() {
    const input = els.input;
    if (!input) return;
    if (isSendBlocked()) return;
    if (
      state.longMessageMode === LONG_MESSAGE_MODE_BLOCK &&
      utf8Length(input.value) > state.byteLimit
    ) {
      updateMetrics();
      return;
    }
    const text = sanitizePlainText(input.value).trim();
    if (!text) return;

    const history = currentHistory();
    if (history.length === 0 || history[history.length - 1] !== text) {
      history.push(text);
      if (history.length > MAX_HISTORY) {
        history.splice(0, history.length - MAX_HISTORY);
      }
    }
    resetHistoryNavigation();

    emit("send_message", {
      text,
      reply_to: state.replyTo ? state.replyTo.id : null,
    });

    input.value = "";
    if (state.conversationKey !== null) {
      state.drafts.delete(state.conversationKey);
      emitDraftNow(state.conversationKey, "");
    }
    if (state.lastTypingSentAt > 0) {
      emit("typing", { active: false });
    }
    state.lastTypingSentAt = 0;
    closeAutocomplete();
    setReply(null);
    updateMetrics();
    input.focus();
  }

  function shouldSendOnEnter(e) {
    if (state.enterMode === ENTER_MODE_CTRL_SEND) {
      return (e.ctrlKey || e.metaKey) && !e.shiftKey;
    }
    return !e.shiftKey;
  }

  function handleKeyDown(e) {
    if (e.isComposing) return;
    const acOpen = state.acItems.length > 0;

    if (acOpen) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        state.acIndex = (state.acIndex + 1) % state.acItems.length;
        renderAutocomplete();
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        state.acIndex = (state.acIndex - 1 + state.acItems.length) % state.acItems.length;
        renderAutocomplete();
        return;
      }
      if (e.key === "Tab") {
        e.preventDefault();
        const count = state.acItems.length;
        const base = state.acIndex >= 0 ? state.acIndex : 0;
        const target = e.shiftKey ? (base - 1 + count) % count : base;
        applyAutocomplete(target);
        return;
      }
      if (e.key === "Enter" && !e.shiftKey) {
        e.preventDefault();
        applyAutocomplete(state.acIndex >= 0 ? state.acIndex : 0);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        closeAutocomplete();
        return;
      }
    }

    if (
      !acOpen &&
      e.key === "Tab" &&
      !e.ctrlKey &&
      !e.altKey &&
      !e.metaKey
    ) {
      if (handleTabCompletion(e.shiftKey === true)) {
        e.preventDefault();
        return;
      }
    }

    if (e.key === "Escape" && state.historyIndex >= 0) {
      if (exitHistoryBrowsing()) {
        e.preventDefault();
        return;
      }
    }

    if (e.key === "Escape" && state.replyTo) {
      e.preventDefault();
      setReply(null);
      emit("cancel_reply");
      return;
    }

    if (e.key === "Enter" && shouldSendOnEnter(e)) {
      e.preventDefault();
      sendCurrentMessage();
      return;
    }

    if (e.key === "ArrowUp") {
      if (navigateHistory(true, els.input)) {
        e.preventDefault();
        return;
      }
    }

    if (e.key === "ArrowDown") {
      if (navigateHistory(false, els.input)) {
        e.preventDefault();
        return;
      }
    }
  }

  function handlePaste(e) {
    const clipboard = e.clipboardData;
    if (!clipboard) return;
    e.preventDefault();
    // Only text/plain is accepted; clipboard HTML is intentionally ignored.
    const raw = clipboard.getData("text/plain") || "";
    const normalized = String(raw).replace(/\r\n?/g, "\n");
    const clean = sanitizePlainText(normalized);
    const input = els.input;
    const start = input.selectionStart ?? input.value.length;
    const end = input.selectionEnd ?? start;
    input.value = input.value.slice(0, start) + clean + input.value.slice(end);
    const caret = start + clean.length;
    input.setSelectionRange(caret, caret);
    resetHistoryNavigation();
    state.tabCycle = null;
    updateMetrics();
    updateAutocomplete();
    if (state.conversationKey !== null) saveDraft(state.conversationKey);
  }

  function init() {
    els.input = document.getElementById("composer-input");
    els.sendBtn = document.getElementById("btn-send-message");
    els.byteCounter = document.getElementById("composer-byte-counter");
    els.warning = document.getElementById("composer-warning");
    els.replyBar = document.getElementById("reply-bar");
    els.replyNick = document.getElementById("reply-bar-nick");
    els.replyPreview = document.getElementById("reply-bar-preview");
    els.cancelReplyBtn = document.getElementById("btn-cancel-reply");
    els.popup = document.getElementById("autocomplete-popup");

    els.input?.addEventListener("input", () => {
      resetHistoryNavigation();
      state.tabCycle = null;
      updateMetrics();
      updateAutocomplete();
      if (state.conversationKey !== null) saveDraft(state.conversationKey);
      if (els.input.value.trim().length > 0) {
        maybeSendTyping();
      }
    });
    els.input?.addEventListener("keydown", handleKeyDown);
    els.input?.addEventListener("paste", handlePaste);
    els.input?.addEventListener("blur", () => {
      if (state.conversationKey !== null) saveDraft(state.conversationKey);
    });
    els.sendBtn?.addEventListener("click", sendCurrentMessage);
    els.cancelReplyBtn?.addEventListener("click", () => {
      setReply(null);
      emit("cancel_reply");
    });

    document.addEventListener("zirc:locale-changed", function () {
      updateMetrics();
    });
    updateMetrics();
  }

  function insertMention(nick) {
    const input = els.input;
    const clean = String(nick || "").replace(/^[@+%~&]+/, "").trim();
    if (!input || !clean) return false;
    const token = `@${clean} `;
    const start = typeof input.selectionStart === "number" ? input.selectionStart : input.value.length;
    const end = typeof input.selectionEnd === "number" ? input.selectionEnd : start;
    const before = input.value.slice(0, start);
    const after = input.value.slice(end);
    const spacer = before.length > 0 && !/\s$/.test(before) ? " " : "";
    input.value = `${before}${spacer}${token}${after}`;
    const caret = before.length + spacer.length + token.length;
    if (typeof input.setSelectionRange === "function") {
      input.setSelectionRange(caret, caret);
    }
    resetHistoryNavigation();
    state.tabCycle = null;
    updateMetrics();
    updateAutocomplete();
    if (state.conversationKey !== null) saveDraft(state.conversationKey);
    input.focus();
    return true;
  }

  window.zircComposer = {
    setReply,
    insertMention,
    setAutocompleteSources({ nicks, channels, recentNicks, recent } = {}) {
      let nicksChanged = false;
      if (Array.isArray(nicks)) {
        state.nicks = nicks;
        nicksChanged = true;
      }
      const recentList = Array.isArray(recentNicks)
        ? recentNicks
        : Array.isArray(recent)
          ? recent
          : null;
      if (recentList) {
        state.recentNicks = recentList;
        nicksChanged = true;
      }
      if (nicksChanged) rebuildNickEntries();
      if (Array.isArray(channels)) {
        state.channels = channels;
        rebuildChannelEntries();
      }
      state.tabCycle = null;
    },
    focus() {
      els.input?.focus();
    },
    clear() {
      resetHistoryNavigation();
      if (els.input) {
        els.input.value = "";
        updateMetrics();
      }
      closeAutocomplete();
      setReply(null);
      // Saved drafts and history for other conversations are intentionally preserved.
    },
    setEnterMode,
    getEnterMode,
    setLongMessageMode,
    getLongMessageMode,
    setByteLimit,
    getByteLimit,
    setConversation,
    getConversation,
    saveDraft,
    restoreDraft,
    getDraft,
    getHistory,
    clearHistory,
    importDrafts,
    exportDrafts,
    flushDraftChanges,
    sanitizeDraft,
    isSensitiveDraft,
    setSuppressDraftEmit(value) {
      suppressDraftEmit = Boolean(value);
      if (suppressDraftEmit) {
        if (draftEmitTimer !== null) clearTimeout(draftEmitTimer);
        draftEmitTimer = null;
        pendingDraftEmit = null;
      }
    },
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
