"use strict";

/**
 * zirc Composer Controller
 * Pure ES2020+ vanilla JS with strict XSS safety (textContent only).
 */
(() => {
  const MAX_LINES = 6;
  const WARN_LINES = 4;
  const SAFE_UTF8_BYTES = 400;
  const TYPING_THROTTLE_MS = 3000;
  const MAX_HISTORY = 50;

  const COMMANDS = [
    "/join",
    "/part",
    "/msg",
    "/me",
    "/nick",
    "/topic",
    "/quit",
    "/whois",
    "/away",
  ];

  const EMOJIS = [
    { code: ":smile:", value: "😄" },
    { code: ":thumbsup:", value: "👍" },
    { code: ":heart:", value: "❤️" },
    { code: ":rocket:", value: "🚀" },
    { code: ":check:", value: "✅" },
    { code: ":wave:", value: "👋" },
  ];

  const encoder = new TextEncoder();

  const state = {
    replyTo: null,
    history: [],
    historyIndex: -1,
    lastTypingSentAt: 0,
    acItems: [],
    acIndex: -1,
    acTriggerStart: 0,
    acTriggerEnd: 0,
    nicks: [],
    channels: [],
  };

  const els = {};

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

  function updateMetrics() {
    const input = els.input;
    if (!input) return;

    const value = input.value;
    const bytes = utf8Length(value);
    const lines = value.split("\n").length;

    // Auto-expand up to MAX_LINES
    input.rows = Math.min(Math.max(lines, 1), MAX_LINES);

    if (els.byteCounter) {
      const parts = bytes > SAFE_UTF8_BYTES ? Math.ceil(bytes / SAFE_UTF8_BYTES) : 1;
      els.byteCounter.textContent =
        parts > 1 ? `${bytes} / ${SAFE_UTF8_BYTES} B (${parts} cz.)` : `${bytes} / ${SAFE_UTF8_BYTES} B`;
      els.byteCounter.classList.toggle("is-over-limit", bytes > SAFE_UTF8_BYTES);
    }

    if (els.warning) {
      const warnings = [];
      if (lines > WARN_LINES) {
        warnings.push(`Długa wiadomość (${lines} linii)`);
      }
      if (bytes > SAFE_UTF8_BYTES) {
        warnings.push("Wiadomość zostanie podzielona");
      }
      if (warnings.length > 0) {
        els.warning.textContent = warnings.join(" · ");
        els.warning.hidden = false;
      } else {
        els.warning.textContent = "";
        els.warning.hidden = true;
      }
    }
  }

  function setReply(reply) {
    state.replyTo = reply || null;
    if (!els.replyBar) return;
    if (!state.replyTo) {
      els.replyBar.hidden = true;
      if (els.replyNick) els.replyNick.textContent = "";
      if (els.replyPreview) els.replyPreview.textContent = "";
      return;
    }
    els.replyBar.hidden = false;
    if (els.replyNick) els.replyNick.textContent = state.replyTo.nick || "";
    if (els.replyPreview) els.replyPreview.textContent = state.replyTo.text || "";
    els.input?.focus();
  }

  function closeAutocomplete() {
    state.acItems = [];
    state.acIndex = -1;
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
      option.className = `autocomplete-option${idx === state.acIndex ? " is-active" : ""}`;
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
  }

  function updateAutocomplete() {
    const input = els.input;
    if (!input) return;
    const caret = input.selectionStart ?? input.value.length;
    const before = input.value.slice(0, caret);

    const match = before.match(/(?:^|\s)([@#/:][^\s]*)$/);
    if (!match) {
      closeAutocomplete();
      return;
    }

    const token = match[1];
    const trigger = token[0];
    const query = token.slice(1).toLowerCase();
    state.acTriggerStart = caret - token.length;
    state.acTriggerEnd = caret;

    let candidates = [];
    if (trigger === "@") {
      candidates = state.nicks
        .filter((n) => n.toLowerCase().startsWith(query))
        .map((n) => ({ label: `@${n}`, insert: n }));
    } else if (trigger === "#") {
      candidates = state.channels
        .filter((c) => c.toLowerCase().startsWith(`#${query}`) || c.toLowerCase().startsWith(query))
        .map((c) => ({ label: c, insert: c }));
    } else if (trigger === "/" && state.acTriggerStart === 0) {
      candidates = COMMANDS.filter((c) => c.startsWith(token.toLowerCase())).map((c) => ({
        label: c,
        insert: c,
      }));
    } else if (trigger === ":") {
      candidates = EMOJIS.filter((e) => e.code.includes(query)).map((e) => ({
        label: `${e.value} ${e.code}`,
        insert: e.value,
      }));
    }

    if (candidates.length === 0) {
      closeAutocomplete();
      return;
    }

    state.acItems = candidates.slice(0, 8);
    state.acIndex = 0;
    renderAutocomplete();
  }

  function applyAutocomplete(index) {
    const item = state.acItems[index];
    const input = els.input;
    if (!item || !input) return;

    const before = input.value.slice(0, state.acTriggerStart);
    const after = input.value.slice(state.acTriggerEnd);
    const suffix = after.startsWith(" ") ? "" : " ";
    const nextValue = `${before}${item.insert}${suffix}${after}`;
    input.value = nextValue;
    const newCaret = before.length + item.insert.length + suffix.length;
    input.setSelectionRange(newCaret, newCaret);

    closeAutocomplete();
    updateMetrics();
    input.focus();
  }

  function maybeSendTyping() {
    const now = Date.now();
    if (now - state.lastTypingSentAt < TYPING_THROTTLE_MS) return;
    state.lastTypingSentAt = now;
    emit("typing", { active: true });
  }

  function sendCurrentMessage() {
    const input = els.input;
    if (!input) return;
    const text = sanitizePlainText(input.value).trim();
    if (!text) return;

    state.history.push(text);
    if (state.history.length > MAX_HISTORY) {
      state.history.shift();
    }
    state.historyIndex = -1;

    emit("send_message", {
      text,
      reply_to: state.replyTo ? state.replyTo.id : null,
    });

    input.value = "";
    state.lastTypingSentAt = 0;
    closeAutocomplete();
    setReply(null);
    updateMetrics();
    input.focus();
  }

  function handleKeyDown(e) {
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
      if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey)) {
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

    if (e.key === "Escape" && state.replyTo) {
      e.preventDefault();
      setReply(null);
      emit("cancel_reply");
      return;
    }

    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      sendCurrentMessage();
      return;
    }

    if (e.key === "ArrowUp" && els.input.value === "" && state.history.length > 0) {
      e.preventDefault();
      if (state.historyIndex === -1) {
        state.historyIndex = state.history.length - 1;
      } else if (state.historyIndex > 0) {
        state.historyIndex -= 1;
      }
      els.input.value = state.history[state.historyIndex];
      updateMetrics();
    }
  }

  function handlePaste(e) {
    const clipboard = e.clipboardData;
    if (!clipboard) return;
    e.preventDefault();
    const raw = clipboard.getData("text/plain");
    const clean = sanitizePlainText(raw);
    const input = els.input;
    const start = input.selectionStart ?? input.value.length;
    const end = input.selectionEnd ?? start;
    input.value = input.value.slice(0, start) + clean + input.value.slice(end);
    const caret = start + clean.length;
    input.setSelectionRange(caret, caret);
    updateMetrics();
    updateAutocomplete();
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
      updateMetrics();
      updateAutocomplete();
      if (els.input.value.trim().length > 0) {
        maybeSendTyping();
      }
    });
    els.input?.addEventListener("keydown", handleKeyDown);
    els.input?.addEventListener("paste", handlePaste);
    els.sendBtn?.addEventListener("click", sendCurrentMessage);
    els.cancelReplyBtn?.addEventListener("click", () => {
      setReply(null);
      emit("cancel_reply");
    });

    updateMetrics();
  }

  window.zircComposer = {
    setReply,
    setAutocompleteSources({ nicks, channels } = {}) {
      if (Array.isArray(nicks)) state.nicks = nicks;
      if (Array.isArray(channels)) state.channels = channels;
    },
    focus() {
      els.input?.focus();
    },
    clear() {
      if (els.input) {
        els.input.value = "";
        updateMetrics();
      }
      closeAutocomplete();
      setReply(null);
    },
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
