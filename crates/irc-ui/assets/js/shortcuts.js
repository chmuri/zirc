/**
 * Central keyboard shortcut registry, context-aware dispatcher, shortcut help
 * overlay and Ctrl+K Quick Switcher modal with focus trap.
 *
 * Uses only safe DOM APIs (no HTML string injection) and no WebView storage.
 */
(function () {
  "use strict";

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }

  // ---------------------------------------------------------------------------
  // Binding normalization / validation
  // ---------------------------------------------------------------------------

  const RESERVED_CTRL_KEYS = ["W", "Q", "T", "N"];

  function canonicalKey(rawKey) {
    if (typeof rawKey !== "string" || rawKey.length === 0) return null;
    let key = rawKey;
    if (key === " ") return "Space";
    const lower = key.toLowerCase();
    if (lower === "esc" || lower === "escape") return "Escape";
    if (lower === "up" || lower === "arrowup" || key === "\u2191") return "ArrowUp";
    if (lower === "down" || lower === "arrowdown" || key === "\u2193") return "ArrowDown";
    if (lower === "left" || lower === "arrowleft" || key === "\u2190") return "ArrowLeft";
    if (lower === "right" || lower === "arrowright" || key === "\u2192") return "ArrowRight";
    if (lower === "pageup" || lower === "pgup") return "PageUp";
    if (lower === "pagedown" || lower === "pgdn") return "PageDown";
    if (lower === "space") return "Space";
    if (lower === "enter" || lower === "return") return "Enter";
    if (lower === "tab") return "Tab";
    if (lower === "home") return "Home";
    if (lower === "end") return "End";
    if (lower === "delete" || lower === "del") return "Delete";
    if (lower === "backspace") return "Backspace";
    if (lower === "contextmenu") return "ContextMenu";
    if (lower === "plus" || key === "=") return "+";
    if (key === "+" || key === "-" || key === "," || key === "/" || key === ".") return key;
    if (/^f([1-9]|1[0-2])$/i.test(key)) return key.toUpperCase();
    if (key.length === 1) return key.toUpperCase();
    // Keep a small allowlist of named keys; reject arbitrary multi-char tokens.
    if (
      [
        "Insert",
        "Pause",
        "PrintScreen",
        "ScrollLock",
        "CapsLock",
        "NumLock",
        "OS",
      ].indexOf(lower) >= 0
    ) {
      return lower.charAt(0).toUpperCase() + lower.slice(1);
    }
    return null;
  }

  function parseBinding(raw) {
    if (typeof raw !== "string") return null;
    let rest = raw.trim();
    if (!rest) return null;
    const mods = { ctrl: false, alt: false, shift: false };
    for (let guard = 0; guard < 6; guard += 1) {
      const plus = rest.indexOf("+");
      if (plus <= 0) break;
      const head = rest.slice(0, plus).trim().toLowerCase();
      let mod = null;
      if (head === "ctrl" || head === "cmd" || head === "command" || head === "meta") {
        mod = "ctrl";
      } else if (head === "alt" || head === "option") {
        mod = "alt";
      } else if (head === "shift") {
        mod = "shift";
      }
      if (!mod) break;
      mods[mod] = true;
      rest = rest.slice(plus + 1).trim();
    }
    if (!rest) return null;
    if (rest.indexOf("..") >= 0) {
      if (rest !== "1..9") return null;
      return { mods: mods, key: "1..9", range: true };
    }
    const key = canonicalKey(rest);
    if (!key) return null;
    return { mods: mods, key: key, range: false };
  }

  function formatBinding(mods, key) {
    const parts = [];
    if (mods.ctrl) parts.push("Ctrl");
    if (mods.alt) parts.push("Alt");
    if (mods.shift) parts.push("Shift");
    parts.push(key);
    return parts.join("+");
  }

  function validateBinding(raw, id) {
    const parsed = parseBinding(raw);
    if (!parsed) return { ok: false, reason: "invalid" };
    let key = parsed.key;
    let range = parsed.range;
    if (id === "select_network") {
      if (!range && /^[1-9]$/.test(key)) {
        key = "1..9";
        range = true;
      }
      if (!range || key !== "1..9") return { ok: false, reason: "invalid" };
    } else if (range) {
      return { ok: false, reason: "invalid" };
    }
    if (parsed.mods.ctrl && RESERVED_CTRL_KEYS.indexOf(key) >= 0) {
      return { ok: false, reason: "reserved" };
    }
    return {
      ok: true,
      combination: formatBinding(parsed.mods, key),
      range: range,
      mods: parsed.mods,
      key: key,
    };
  }

  function parseCombination(combination) {
    const parsed = parseBinding(combination);
    if (!parsed) return null;
    return {
      mods: parsed.mods,
      key: parsed.key,
      range: parsed.range,
      combination: formatBinding(parsed.mods, parsed.key),
    };
  }

  function comboFromEvent(ev) {
    if (!ev) return null;
    let key = typeof ev.key === "string" ? ev.key : "";
    if (!key) return null;
    if (
      key === "Control" ||
      key === "Meta" ||
      key === "Alt" ||
      key === "Shift" ||
      key === "OS" ||
      key === "CapsLock" ||
      key === "Dead" ||
      key === "Unidentified" ||
      key === "Process"
    ) {
      return null;
    }
    const mods = {
      ctrl: Boolean(ev.ctrlKey || ev.metaKey),
      alt: Boolean(ev.altKey),
      shift: Boolean(ev.shiftKey),
    };
    // Zoom-in on US layouts arrives as Ctrl+Shift+"=" / Ctrl+"+"; keep it
    // equivalent to Ctrl++ regardless of the shift state.
    if (mods.ctrl && !mods.alt && (key === "+" || key === "=")) {
      key = "+";
      mods.shift = false;
    }
    const canonical = canonicalKey(key);
    if (!canonical) return null;
    return formatBinding(mods, canonical);
  }

  function matchRangeDigit(binding, combo) {
    const parsed = parseCombination(binding);
    if (!parsed || !parsed.range) return null;
    const prefix = binding.slice(0, binding.length - "1..9".length);
    if (combo.indexOf(prefix) !== 0) return null;
    const remainder = combo.slice(prefix.length);
    return /^[1-9]$/.test(remainder) ? remainder : null;
  }

  // ---------------------------------------------------------------------------
  // Static labels (explicit keys keep the i18n scanner happy)
  // ---------------------------------------------------------------------------

  function labelFor(id) {
    switch (id) {
      case "quick_switch":
        return t("settings.shortcuts.action.quick_switch");
      case "search":
        return t("settings.shortcuts.action.search");
      case "toggle_sidebar":
        return t("settings.shortcuts.action.toggle_sidebar");
      case "toggle_context":
        return t("settings.shortcuts.action.toggle_context");
      case "prev_channel":
        return t("settings.shortcuts.action.prev_channel");
      case "next_channel":
        return t("settings.shortcuts.action.next_channel");
      case "prev_unread":
        return t("settings.shortcuts.action.prev_unread");
      case "next_unread":
        return t("settings.shortcuts.action.next_unread");
      case "select_network":
        return t("settings.shortcuts.action.select_network");
      case "zoom_in":
        return t("settings.shortcuts.action.zoom_in");
      case "zoom_out":
        return t("settings.shortcuts.action.zoom_out");
      case "zoom_reset":
        return t("settings.shortcuts.action.zoom_reset");
      case "mark_all_read":
        return t("settings.shortcuts.action.mark_all_read");
      case "open_settings":
        return t("settings.shortcuts.action.open_settings");
      case "help":
        return t("settings.shortcuts.action.help");
      case "escape":
        return t("settings.shortcuts.action.escape");
      case "jump_bottom":
        return t("settings.shortcuts.action.jump_bottom");
      case "page_up":
        return t("settings.shortcuts.action.page_up");
      case "page_down":
        return t("settings.shortcuts.action.page_down");
      case "tab_next":
        return t("settings.shortcuts.action.tab_next");
      case "tab_prev":
        return t("settings.shortcuts.action.tab_prev");
      case "composer_send":
        return t("settings.shortcuts.action.composer_send");
      case "composer_newline":
        return t("settings.shortcuts.action.composer_newline");
      case "composer_history_prev":
        return t("settings.shortcuts.action.composer_history_prev");
      case "composer_history_next":
        return t("settings.shortcuts.action.composer_history_next");
      case "composer_complete":
        return t("settings.shortcuts.action.composer_complete");
      case "composer_escape":
        return t("settings.shortcuts.action.composer_escape");
      case "modal_escape":
        return t("settings.shortcuts.action.modal_escape");
      case "modal_tab_next":
        return t("settings.shortcuts.action.modal_tab_next");
      case "modal_tab_prev":
        return t("settings.shortcuts.action.modal_tab_prev");
      default:
        return t("settings.shortcuts.action.unknown");
    }
  }

  function contextLabel(context) {
    if (context === "composer") return t("settings.shortcuts.context.composer");
    if (context === "modal") return t("settings.shortcuts.context.modal");
    return t("settings.shortcuts.context.global");
  }

  function entryLabel(entry) {
    if (entry && typeof entry.label === "string" && entry.label.length > 0) return entry.label;
    return labelFor(entry ? entry.id : "");
  }

  // ---------------------------------------------------------------------------
  // Registry
  // ---------------------------------------------------------------------------

  const DEFAULT_DEFINITIONS = [
    {
      id: "quick_switch",
      defaultKeys: "Ctrl+K",
      action: "quickSwitch",
      context: "global",
    },
    {
      id: "search",
      defaultKeys: "Ctrl+F",
      action: "search",
      context: "global",
    },
    {
      id: "toggle_sidebar",
      defaultKeys: "Ctrl+B",
      action: "toggleSidebar",
      context: "global",
    },
    {
      id: "toggle_context",
      defaultKeys: "Ctrl+U",
      action: "toggleUserList",
      context: "global",
    },
    {
      id: "prev_channel",
      defaultKeys: "Alt+ArrowUp",
      action: "prevChannel",
      context: "global",
    },
    {
      id: "next_channel",
      defaultKeys: "Alt+ArrowDown",
      action: "nextChannel",
      context: "global",
    },
    {
      id: "prev_unread",
      defaultKeys: "Alt+Shift+ArrowUp",
      action: "prevUnreadChannel",
      context: "global",
    },
    {
      id: "next_unread",
      defaultKeys: "Alt+Shift+ArrowDown",
      action: "nextUnreadChannel",
      context: "global",
    },
    {
      id: "select_network",
      defaultKeys: "Alt+1..9",
      action: "selectChannelIndex",
      context: "global",
    },
    {
      id: "zoom_in",
      defaultKeys: "Ctrl++",
      action: "zoomIn",
      context: "global",
    },
    {
      id: "zoom_out",
      defaultKeys: "Ctrl+-",
      action: "zoomOut",
      context: "global",
    },
    {
      id: "zoom_reset",
      defaultKeys: "Ctrl+0",
      action: "zoomReset",
      context: "global",
    },
    {
      id: "mark_all_read",
      defaultKeys: "Shift+Escape",
      action: "markAllRead",
      context: "global",
    },
    {
      id: "open_settings",
      defaultKeys: "Ctrl+,",
      action: "openSettings",
      context: "global",
    },
    {
      id: "help",
      defaultKeys: "Ctrl+/",
      action: "openHelp",
      context: "global",
    },
    {
      id: "escape",
      defaultKeys: "Escape",
      action: "escape",
      context: "global",
    },
    {
      id: "jump_bottom",
      defaultKeys: "End",
      action: "jumpBottom",
      context: "global",
    },
    {
      id: "page_up",
      defaultKeys: "PageUp",
      action: "pageUp",
      context: "global",
    },
    {
      id: "page_down",
      defaultKeys: "PageDown",
      action: "pageDown",
      context: "global",
    },
    {
      id: "tab_next",
      defaultKeys: "Tab",
      action: "focusNext",
      context: "global",
      passive: true,
      rebindable: false,
    },
    {
      id: "tab_prev",
      defaultKeys: "Shift+Tab",
      action: "focusPrev",
      context: "global",
      passive: true,
      rebindable: false,
    },
    {
      id: "composer_send",
      defaultKeys: "Enter",
      action: "composerSend",
      context: "composer",
      delegated: true,
      rebindable: false,
    },
    {
      id: "composer_newline",
      defaultKeys: "Shift+Enter",
      action: "composerNewline",
      context: "composer",
      delegated: true,
      rebindable: false,
    },
    {
      id: "composer_history_prev",
      defaultKeys: "ArrowUp",
      action: "composerHistoryPrev",
      context: "composer",
      delegated: true,
      rebindable: false,
    },
    {
      id: "composer_history_next",
      defaultKeys: "ArrowDown",
      action: "composerHistoryNext",
      context: "composer",
      delegated: true,
      rebindable: false,
    },
    {
      id: "composer_complete",
      defaultKeys: "Tab",
      action: "composerComplete",
      context: "composer",
      delegated: true,
      rebindable: false,
    },
    {
      id: "composer_escape",
      defaultKeys: "Escape",
      action: "composerEscape",
      context: "composer",
      delegated: true,
      rebindable: false,
    },
    {
      id: "modal_escape",
      defaultKeys: "Escape",
      action: "escape",
      context: "modal",
      delegated: true,
      rebindable: false,
    },
    {
      id: "modal_tab_next",
      defaultKeys: "Tab",
      action: "focusNext",
      context: "modal",
      delegated: true,
      rebindable: false,
    },
    {
      id: "modal_tab_prev",
      defaultKeys: "Shift+Tab",
      action: "focusPrev",
      context: "modal",
      delegated: true,
      rebindable: false,
    },
  ];

  const registry = new Map();
  const order = [];

  function createEntry(def) {
    const entry = {
      id: def.id,
      defaultKeys: def.defaultKeys,
      keys: def.defaultKeys,
      action: def.action,
      context: def.context || "global",
      label: typeof def.label === "string" ? def.label : null,
      rebindable: def.rebindable !== false,
      passive: def.passive === true,
      delegated: def.delegated === true,
      custom: def.custom === true,
      handler: typeof def.handler === "function" ? def.handler : null,
    };
    return entry;
  }

  function publicEntry(entry) {
    return {
      id: entry.id,
      keys: entry.keys,
      defaultKeys: entry.defaultKeys,
      action: entry.action,
      context: entry.context,
      labelKey: "settings.shortcuts.action." + entry.id,
      label: entryLabel(entry),
      rebindable: entry.rebindable,
      passive: entry.passive,
      delegated: entry.delegated,
      custom: entry.custom,
      overridden: entry.keys !== entry.defaultKeys,
    };
  }

  function initRegistry() {
    for (const def of DEFAULT_DEFINITIONS) {
      const entry = createEntry(def);
      registry.set(entry.id, entry);
      order.push(entry.id);
    }
  }

  initRegistry();

  function emitChanged() {
    if (typeof document === "undefined" || typeof CustomEvent !== "function") return;
    try {
      document.dispatchEvent(
        new CustomEvent("zirc:shortcuts-changed", { detail: { overrides: toOverrides() } })
      );
    } catch (_err) {
      // Registry state remains updated even if CustomEvent is unavailable.
    }
  }

  function toOverrides() {
    const overrides = {};
    for (const id of order) {
      const entry = registry.get(id);
      if (entry && entry.keys !== entry.defaultKeys) overrides[id] = entry.keys;
    }
    return overrides;
  }

  function bindingsOverlap(a, b) {
    if (a === b) return true;
    if (typeof a !== "string" || typeof b !== "string") return false;
    if (a.indexOf("1..9") >= 0 && matchRangeDigit(a, b)) return true;
    if (b.indexOf("1..9") >= 0 && matchRangeDigit(b, a)) return true;
    return false;
  }

  function conflictWithEntry(candidate, keys) {
    for (const id of order) {
      if (id === candidate.id) continue;
      const other = registry.get(id);
      if (!other || other.context !== candidate.context) continue;
      if (bindingsOverlap(other.keys, keys)) return other;
    }
    return null;
  }

  function conflictWith(id, newKeys) {
    const entry = registry.get(id);
    if (!entry) return null;
    const validation = validateBinding(newKeys, id);
    if (!validation.ok) return null;
    const candidate = { id: id, context: entry.context };
    return conflictWithEntry(candidate, validation.combination);
  }

  function detectConflicts() {
    const entries = [];
    for (const id of order) {
      const entry = registry.get(id);
      if (entry) entries.push(entry);
    }
    const conflicts = [];
    for (let i = 0; i < entries.length; i += 1) {
      for (let j = i + 1; j < entries.length; j += 1) {
        const a = entries[i];
        const b = entries[j];
        if (a.context !== b.context) continue;
        if (!bindingsOverlap(a.keys, b.keys)) continue;
        conflicts.push({
          keys: a.keys,
          context: a.context,
          ids: [a.id, b.id],
        });
      }
    }
    return conflicts;
  }

  function get(id) {
    const entry = registry.get(id);
    return entry ? publicEntry(entry) : null;
  }

  function getAll() {
    return order.map(function (id) {
      return publicEntry(registry.get(id));
    });
  }

  function register(id, keys, handler, opts) {
    if (typeof id !== "string" || id.length === 0) return { ok: false, reason: "invalid" };
    if (registry.has(id)) return { ok: false, reason: "exists" };
    const options = opts && typeof opts === "object" ? opts : {};
    const validation = validateBinding(keys, id);
    if (!validation.ok) return { ok: false, reason: validation.reason };
    if (validation.range) return { ok: false, reason: "invalid" };
    const candidate = {
      id: id,
      context: typeof options.context === "string" ? options.context : "global",
      keys: validation.combination,
    };
    const conflict = conflictWithEntry(candidate, validation.combination);
    if (conflict) {
      return { ok: false, reason: "conflict", conflict: conflict.id, keys: validation.combination };
    }
    const entry = createEntry({
      id: id,
      defaultKeys: validation.combination,
      action: options.action || id,
      context: candidate.context,
      label: typeof options.label === "string" ? options.label : null,
      rebindable: options.rebindable !== false,
      passive: options.passive === true,
      delegated: options.delegated === true,
      custom: true,
      handler: handler,
    });
    registry.set(id, entry);
    order.push(id);
    emitChanged();
    return { ok: true, entry: publicEntry(entry) };
  }

  function rebind(id, newKeys) {
    const entry = registry.get(id);
    if (!entry) return { ok: false, reason: "unknown" };
    if (!entry.rebindable) return { ok: false, reason: "fixed" };
    const validation = validateBinding(newKeys, id);
    if (!validation.ok) return { ok: false, reason: validation.reason };
    const conflict = conflictWithEntry(entry, validation.combination);
    if (conflict) {
      return {
        ok: false,
        reason: "conflict",
        conflict: conflict.id,
        keys: conflict.keys,
      };
    }
    entry.keys = validation.combination;
    emitChanged();
    return {
      ok: true,
      id: id,
      keys: entry.keys,
      overridden: entry.keys !== entry.defaultKeys,
    };
  }

  function resetDefaults(id) {
    if (typeof id === "string" && id.length > 0) {
      const entry = registry.get(id);
      if (!entry) return false;
      entry.keys = entry.defaultKeys;
      emitChanged();
      return true;
    }
    for (const key of order) {
      const entry = registry.get(key);
      if (entry) entry.keys = entry.defaultKeys;
    }
    emitChanged();
    return true;
  }

  function applyOverrides(map) {
    const incoming = map && typeof map === "object" ? map : {};
    for (const id of order) {
      const entry = registry.get(id);
      if (!entry) continue;
      entry.keys = entry.defaultKeys;
      if (!Object.prototype.hasOwnProperty.call(incoming, id)) continue;
      if (!entry.rebindable) continue;
      const raw = incoming[id];
      if (typeof raw !== "string") continue;
      const validation = validateBinding(raw, id);
      if (!validation.ok) continue;
      if (validation.combination === entry.defaultKeys) continue;
      const conflict = conflictWithEntry(entry, validation.combination);
      if (conflict) continue;
      entry.keys = validation.combination;
    }
    emitChanged();
    return toOverrides();
  }

  function exportOverrides() {
    return toOverrides();
  }

  // ---------------------------------------------------------------------------
  // Quick Switcher modal (Ctrl+K)
  // ---------------------------------------------------------------------------

  const QUICK_SWITCH_DEBOUNCE_MS = 80;
  const QUICK_SWITCH_LIST_ID = "zirc-quick-switcher-list";
  const QUICK_SWITCH_SETTINGS_SECTIONS = [
    "general",
    "appearance",
    "messages",
    "notifications",
    "shortcuts",
    "history",
    "privacy",
    "advanced",
  ];
  const QUICK_SWITCH_GLYPHS = {
    channel: "#",
    dm: "@",
    network: "\u25C9",
    settings: "\u2699",
  };

  let lastFocusedElement = null;
  let activeModal = null;
  let activeSwitcher = null;

  function getFocusable(container) {
    return Array.prototype.slice.call(
      container.querySelectorAll(
        'button, input, select, textarea, [tabindex]:not([tabindex="-1"])'
      )
    );
  }

  function settingsSectionLabel(section) {
    switch (section) {
      case "general":
        return t("settings.section.general");
      case "appearance":
        return t("settings.section.appearance");
      case "messages":
        return t("settings.section.messages");
      case "notifications":
        return t("settings.section.notifications");
      case "shortcuts":
        return t("settings.section.shortcuts");
      case "history":
        return t("settings.section.history");
      case "privacy":
        return t("settings.section.privacy");
      case "advanced":
        return t("settings.section.advanced");
      default:
        return t("settings.section.general");
    }
  }

  function foldSearchChar(ch) {
    const lower = String(ch || "").toLowerCase();
    if (lower.length === 0) return "";
    switch (lower.charAt(0)) {
      case "\u0105":
        return "a";
      case "\u0107":
        return "c";
      case "\u0119":
        return "e";
      case "\u0142":
        return "l";
      case "\u0144":
        return "n";
      case "\u00f3":
        return "o";
      case "\u015b":
        return "s";
      case "\u017a":
        return "z";
      case "\u017c":
        return "z";
      default:
        return lower.charAt(0);
    }
  }

  function localFuzzyMatch(query, label) {
    const rawQuery = typeof query === "string" ? query : "";
    const rawLabel = typeof label === "string" ? label : "";
    const qChars = Array.from(rawQuery);
    const lChars = Array.from(rawLabel);
    if (qChars.length === 0) return { score: 0, indices: [] };
    const qFolded = qChars.map(foldSearchChar);
    const lFolded = lChars.map(foldSearchChar);
    const indices = [];
    let qi = 0;
    let score = 0;
    let prevIdx = -1;
    let prevChar = null;
    for (let i = 0; i < lFolded.length && qi < qFolded.length; i += 1) {
      if (lFolded[i] !== qFolded[qi]) {
        prevChar = lChars[i];
        continue;
      }
      score += 10;
      if (i === 0 && qi === 0) score += 20;
      if (prevIdx === i - 1) score += 15;
      if (prevChar !== null) {
        const boundary = "#-_ /".indexOf(prevChar) >= 0;
        const prevLower =
          prevChar !== prevChar.toUpperCase() && prevChar === prevChar.toLowerCase();
        const curr = lChars[i];
        const currUpper = curr !== curr.toLowerCase() && curr === curr.toUpperCase();
        if (boundary || (prevLower && currUpper)) score += 12;
      }
      indices.push(i);
      prevIdx = i;
      qi += 1;
      prevChar = lChars[i];
    }
    if (qi < qFolded.length) return null;
    const lenPenalty = Math.min(50, Math.max(0, lChars.length - qChars.length));
    return { score: score - lenPenalty, indices: indices };
  }

  function buildQuickSwitchSettingsItems() {
    const out = [];
    for (const section of QUICK_SWITCH_SETTINGS_SECTIONS) {
      out.push({
        kind: "settings",
        section: section,
        label: t("shortcuts.quick.settings_prefix", { name: settingsSectionLabel(section) }),
        description: "",
        serverId: null,
        channelId: null,
        score: null,
      });
    }
    return out;
  }

  function normalizeQuickSwitchItem(raw) {
    if (!raw || typeof raw !== "object") return null;
    const kindRaw = typeof raw.kind === "string" ? raw.kind.trim().toLowerCase() : "";
    let kind = "channel";
    if (kindRaw === "dm" || kindRaw === "direct" || kindRaw === "directmessage" || kindRaw === "direct_message") {
      kind = "dm";
    } else if (kindRaw === "network") {
      kind = "network";
    } else if (kindRaw === "settings") {
      kind = "settings";
    } else if (kindRaw === "channel") {
      kind = "channel";
    } else if (raw.section) {
      kind = "settings";
    }
    const serverId = raw.serverId !== undefined ? raw.serverId : raw.server_id;
    const channelId = raw.channelId !== undefined ? raw.channelId : raw.channel_id;
    const label =
      typeof raw.label === "string"
        ? raw.label
        : typeof raw.section === "string"
          ? raw.section
          : "";
    let description = "";
    if (typeof raw.description === "string") description = raw.description;
    else if (typeof raw.serverName === "string") description = raw.serverName;
    else if (typeof raw.server_name === "string") description = raw.server_name;
    const score =
      typeof raw.score === "number" && Number.isFinite(raw.score) ? raw.score : null;
    return {
      raw: raw,
      kind: kind,
      label: label,
      description: description,
      serverId: serverId === undefined ? null : serverId,
      channelId: channelId === undefined ? null : channelId,
      section: typeof raw.section === "string" ? raw.section : null,
      score: score,
    };
  }

  function closeQuickSwitcher(restoreFocus) {
    if (activeSwitcher) {
      if (activeSwitcher.timer !== null) {
        clearTimeout(activeSwitcher.timer);
        activeSwitcher.timer = null;
      }
      activeSwitcher = null;
    }
    if (!activeModal) return;
    const backdrop = activeModal;
    activeModal = null;
    if (backdrop.parentNode) backdrop.parentNode.removeChild(backdrop);
    const target = lastFocusedElement;
    lastFocusedElement = null;
    if (
      restoreFocus !== false &&
      target &&
      typeof target.focus === "function"
    ) {
      try {
        target.focus();
      } catch (_err) {
        // Focus restoration is best-effort.
      }
    }
  }

  function openQuickSwitcher(options, legacyOnSelect) {
    if (helpOverlay) closeShortcutsHelp(false);
    if (activeModal) closeQuickSwitcher(false);
    lastFocusedElement = document.activeElement;

    const isLegacy = Array.isArray(options);
    const opts = isLegacy
      ? { localItems: options, onSelect: legacyOnSelect, settings: false }
      : options && typeof options === "object"
        ? options
        : {};
    const onSelect =
      typeof opts.onSelect === "function"
        ? opts.onSelect
        : typeof legacyOnSelect === "function"
          ? legacyOnSelect
          : null;

    const backdrop = document.createElement("div");
    backdrop.className = "zirc-modal-backdrop";

    const modal = document.createElement("div");
    modal.className = "zirc-modal zirc-quick-switcher";
    modal.setAttribute("role", "dialog");
    modal.setAttribute("aria-modal", "true");
    modal.setAttribute("aria-label", t("shortcuts.quick.aria"));

    const input = document.createElement("input");
    input.type = "text";
    input.placeholder = t("shortcuts.quick.placeholder");
    input.setAttribute("role", "combobox");
    input.setAttribute("aria-label", t("shortcuts.quick.input_aria"));
    input.setAttribute("aria-expanded", "true");
    input.setAttribute("aria-autocomplete", "list");
    input.setAttribute("aria-controls", QUICK_SWITCH_LIST_ID);
    input.setAttribute("autocomplete", "off");
    input.setAttribute("spellcheck", "false");
    input.value = typeof opts.query === "string" ? opts.query : "";
    modal.appendChild(input);

    const list = document.createElement("div");
    list.id = QUICK_SWITCH_LIST_ID;
    list.setAttribute("role", "listbox");
    list.setAttribute("aria-label", t("shortcuts.quick.list_aria"));
    modal.appendChild(list);

    const empty = document.createElement("p");
    empty.className = "zirc-quick-switcher-empty";
    empty.textContent = t("shortcuts.quick.empty");
    empty.hidden = true;
    modal.appendChild(empty);

    backdrop.appendChild(modal);

    const switcher = {
      modal: modal,
      input: input,
      list: list,
      empty: empty,
      onSelect: onSelect,
      onQueryChange: typeof opts.onQueryChange === "function" ? opts.onQueryChange : null,
      query: input.value,
      localItems: (Array.isArray(opts.localItems) ? opts.localItems : [])
        .map(normalizeQuickSwitchItem)
        .filter(Boolean),
      settingsItems:
        opts.settings === false ? [] : buildQuickSwitchSettingsItems(),
      remoteItems: (Array.isArray(opts.remoteItems) ? opts.remoteItems : [])
        .map(normalizeQuickSwitchItem)
        .filter(Boolean),
      remoteForQuery: null,
      visibleItems: [],
      optionNodes: [],
      selectedIndex: -1,
      timer: null,
      isStatic: isLegacy || opts.static === true,
      render: null,
    };

    function computeVisibleItems() {
      const q = switcher.query;
      const remoteDisplay = [];
      if (switcher.remoteForQuery === q || q.length === 0) {
        for (const item of switcher.remoteItems) remoteDisplay.push(item);
      } else {
        const scored = [];
        for (const item of switcher.remoteItems) {
          const match = localFuzzyMatch(q, item.label);
          if (!match) continue;
          scored.push({ item: item, score: match.score });
        }
        scored.sort(function (a, b) {
          if (b.score !== a.score) return b.score - a.score;
          return a.item.label < b.item.label ? -1 : a.item.label > b.item.label ? 1 : 0;
        });
        for (const entry of scored) remoteDisplay.push(entry.item);
      }
      const localSource = switcher.localItems.concat(switcher.settingsItems);
      const localDisplay = [];
      if (q.length === 0) {
        for (const item of localSource) localDisplay.push(item);
      } else {
        const scored = [];
        for (const item of localSource) {
          const match = localFuzzyMatch(q, item.label);
          if (!match) continue;
          scored.push({ item: item, score: match.score });
        }
        scored.sort(function (a, b) {
          if (b.score !== a.score) return b.score - a.score;
          return a.item.label < b.item.label ? -1 : a.item.label > b.item.label ? 1 : 0;
        });
        for (const entry of scored) localDisplay.push(entry.item);
      }
      return remoteDisplay.concat(localDisplay);
    }

    function appendHighlighted(container, label, query) {
      const text = typeof label === "string" ? label : "";
      const chars = Array.from(text);
      const match =
        typeof query === "string" && query.length > 0 ? localFuzzyMatch(query, text) : null;
      if (!match || match.indices.length === 0) {
        container.textContent = text;
        return;
      }
      const markSet = new Set(match.indices);
      let buffer = "";
      for (let i = 0; i < chars.length; i += 1) {
        if (markSet.has(i)) {
          if (buffer.length > 0) {
            container.appendChild(document.createTextNode(buffer));
            buffer = "";
          }
          const mark = document.createElement("mark");
          mark.textContent = chars[i];
          container.appendChild(mark);
        } else {
          buffer += chars[i];
        }
      }
      if (buffer.length > 0) container.appendChild(document.createTextNode(buffer));
    }

    function updateSelection() {
      const nodes = switcher.optionNodes || [];
      for (let i = 0; i < nodes.length; i += 1) {
        nodes[i].setAttribute("aria-selected", i === switcher.selectedIndex ? "true" : "false");
      }
      const active =
        switcher.selectedIndex >= 0 && switcher.selectedIndex < nodes.length
          ? nodes[switcher.selectedIndex]
          : null;
      if (active && active.id) input.setAttribute("aria-activedescendant", active.id);
      else if (typeof input.removeAttribute === "function") input.removeAttribute("aria-activedescendant");
      else input.setAttribute("aria-activedescendant", "");
      if (active && typeof active.scrollIntoView === "function") {
        try {
          active.scrollIntoView({ block: "nearest" });
        } catch (_err) {
          // Scrolling is best-effort in non-layout test environments.
        }
      }
    }

    function render() {
      const visible = computeVisibleItems();
      switcher.visibleItems = visible;
      if (switcher.selectedIndex >= visible.length) switcher.selectedIndex = visible.length - 1;
      if (switcher.selectedIndex < 0 && visible.length > 0) switcher.selectedIndex = 0;
      while (list.firstChild) list.removeChild(list.firstChild);
      switcher.optionNodes = [];
      switcher.empty.textContent = t("shortcuts.quick.empty");
      if (visible.length === 0) {
        switcher.selectedIndex = -1;
        switcher.empty.hidden = false;
        if (typeof input.removeAttribute === "function") input.removeAttribute("aria-activedescendant");
        else input.setAttribute("aria-activedescendant", "");
        return;
      }
      switcher.empty.hidden = true;
      for (let idx = 0; idx < visible.length; idx += 1) {
        const item = visible[idx];
        const option = document.createElement("div");
        option.className = "zirc-quick-switcher-item";
        option.id = QUICK_SWITCH_LIST_ID + "-option-" + idx;
        option.setAttribute("role", "option");
        option.setAttribute("tabindex", "-1");
        option.setAttribute("aria-selected", idx === switcher.selectedIndex ? "true" : "false");
        option.setAttribute("data-kind", item.kind);

        const icon = document.createElement("span");
        icon.className = "zirc-quick-switcher-icon";
        icon.setAttribute("aria-hidden", "true");
        icon.textContent = QUICK_SWITCH_GLYPHS[item.kind] || "#";
        option.appendChild(icon);

        const textWrap = document.createElement("span");
        textWrap.className = "zirc-quick-switcher-text";
        const label = document.createElement("span");
        label.className = "zirc-quick-switcher-label";
        appendHighlighted(label, item.label, switcher.query);
        textWrap.appendChild(label);
        if (item.description && item.description !== item.label) {
          const desc = document.createElement("span");
          desc.className = "zirc-quick-switcher-description";
          desc.textContent = item.description;
          textWrap.appendChild(desc);
        }
        option.appendChild(textWrap);

        if (item.score !== null && typeof item.score === "number") {
          const scoreEl = document.createElement("span");
          scoreEl.className = "zirc-quick-switcher-score";
          scoreEl.setAttribute("aria-hidden", "true");
          scoreEl.textContent = String(item.score);
          option.appendChild(scoreEl);
        }

        option.addEventListener("mousedown", function (ev) {
          ev.preventDefault();
        });
        (function (captured) {
          option.addEventListener("click", function () {
            selectItem(captured);
          });
        })(item);

        switcher.optionNodes.push(option);
        list.appendChild(option);
      }
      updateSelection();
    }

    function selectItem(item) {
      if (!item) return;
      const restoreFocus = item.kind !== "settings";
      closeQuickSwitcher(restoreFocus);
      if (typeof switcher.onSelect === "function") switcher.onSelect(item);
    }

    function moveSelection(delta) {
      const len = switcher.visibleItems.length;
      if (len === 0) return;
      if (switcher.selectedIndex < 0) {
        switcher.selectedIndex = delta > 0 ? 0 : len - 1;
      } else {
        switcher.selectedIndex = (switcher.selectedIndex + delta + len) % len;
      }
      updateSelection();
    }

    function applyQuery(value) {
      switcher.query = value;
      switcher.selectedIndex = 0;
      render();
      if (!switcher.isStatic && typeof switcher.onQueryChange === "function") {
        if (switcher.timer !== null) clearTimeout(switcher.timer);
        switcher.timer = setTimeout(function () {
          switcher.timer = null;
          if (!activeSwitcher || activeSwitcher !== switcher) return;
          switcher.onQueryChange(switcher.query);
        }, QUICK_SWITCH_DEBOUNCE_MS);
      }
    }

    switcher.render = render;

    input.addEventListener("input", function () {
      applyQuery(input.value);
    });

    modal.addEventListener("keydown", function (ev) {
      if (!ev) return;
      if (ev.isComposing) return;
      if (ev.key === "Escape" || ev.key === "Esc") {
        ev.preventDefault();
        ev.stopPropagation();
        closeQuickSwitcher(true);
        return;
      }
      if (ev.key === "ArrowDown") {
        ev.preventDefault();
        ev.stopPropagation();
        moveSelection(1);
        return;
      }
      if (ev.key === "ArrowUp") {
        ev.preventDefault();
        ev.stopPropagation();
        moveSelection(-1);
        return;
      }
      if (ev.key === "Home") {
        if (switcher.visibleItems.length > 0) {
          ev.preventDefault();
          switcher.selectedIndex = 0;
          updateSelection();
        }
        return;
      }
      if (ev.key === "End") {
        if (switcher.visibleItems.length > 0) {
          ev.preventDefault();
          switcher.selectedIndex = switcher.visibleItems.length - 1;
          updateSelection();
        }
        return;
      }
      if (ev.key === "Enter") {
        ev.preventDefault();
        ev.stopPropagation();
        const selected =
          switcher.selectedIndex >= 0
            ? switcher.visibleItems[switcher.selectedIndex]
            : null;
        if (selected) selectItem(selected);
        return;
      }
      if (ev.key === "Tab") {
        ev.stopPropagation();
        const focusable = getFocusable(modal);
        if (focusable.length === 0) {
          ev.preventDefault();
          input.focus();
          return;
        }
        const first = focusable[0];
        const last = focusable[focusable.length - 1];
        const active = document.activeElement;
        if (
          ev.shiftKey &&
          (active === first || active === last || (typeof modal.contains === "function" && !modal.contains(active)))
        ) {
          ev.preventDefault();
          last.focus();
        } else if (
          !ev.shiftKey &&
          (active === last || active === first || (typeof modal.contains === "function" && !modal.contains(active)))
        ) {
          ev.preventDefault();
          first.focus();
        }
      }
    });

    backdrop.addEventListener("click", function (ev) {
      if (ev && ev.target === backdrop) closeQuickSwitcher(true);
    });

    document.body.appendChild(backdrop);
    activeModal = backdrop;
    activeSwitcher = switcher;
    render();
    input.focus();

    return {
      setResults: function (items, forQuery) {
        if (!activeSwitcher || activeSwitcher !== switcher) return false;
        const q = typeof forQuery === "string" ? forQuery : switcher.query;
        if (q !== switcher.query) return false;
        switcher.remoteItems = (Array.isArray(items) ? items : [])
          .map(normalizeQuickSwitchItem)
          .filter(Boolean);
        switcher.remoteForQuery = switcher.query;
        render();
        return true;
      },
      setQuery: function (value) {
        if (!activeSwitcher || activeSwitcher !== switcher) return false;
        const next = typeof value === "string" ? value : "";
        input.value = next;
        applyQuery(next);
        return true;
      },
      getQuery: function () {
        return switcher.query;
      },
      close: function () {
        closeQuickSwitcher(true);
      },
      isOpen: function () {
        return activeSwitcher === switcher;
      },
    };
  }

  // ---------------------------------------------------------------------------
  // Shortcut help overlay (Ctrl+/)
  // ---------------------------------------------------------------------------

  let helpOverlay = null;

  function buildShortcutHelpTable() {
    const table = document.createElement("table");
    table.className = "zirc-shortcuts-table";
    table.setAttribute("aria-label", t("html.shortcuts"));

    const thead = document.createElement("thead");
    const headRow = document.createElement("tr");
    const actionHead = document.createElement("th");
    actionHead.className = "zirc-shortcuts-label";
    actionHead.scope = "col";
    actionHead.textContent = t("shortcuts.help.col_action");
    const keysHead = document.createElement("th");
    keysHead.className = "zirc-shortcuts-key";
    keysHead.scope = "col";
    keysHead.textContent = t("shortcuts.help.col_keys");
    const contextHead = document.createElement("th");
    contextHead.className = "zirc-shortcuts-context";
    contextHead.scope = "col";
    contextHead.textContent = t("shortcuts.help.col_context");
    headRow.appendChild(actionHead);
    headRow.appendChild(keysHead);
    headRow.appendChild(contextHead);
    thead.appendChild(headRow);
    table.appendChild(thead);

    const tbody = document.createElement("tbody");
    const entries = getAll();
    for (const entry of entries) {
      const tr = document.createElement("tr");
      tr.className = "zirc-shortcuts-row";
      tr.setAttribute("data-shortcut-id", entry.id);
      const labelCell = document.createElement("th");
      labelCell.className = "zirc-shortcuts-label";
      labelCell.scope = "row";
      labelCell.textContent = entryLabel(entry);
      const keyCell = document.createElement("td");
      keyCell.className = "zirc-shortcuts-key";
      const kbd = document.createElement("kbd");
      kbd.className = "zirc-shortcuts-kbd";
      kbd.textContent = entry.keys;
      keyCell.appendChild(kbd);
      const contextCell = document.createElement("td");
      contextCell.className = "zirc-shortcuts-context";
      contextCell.textContent = contextLabel(entry.context);
      tr.appendChild(labelCell);
      tr.appendChild(keyCell);
      tr.appendChild(contextCell);
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
    return table;
  }

  function renderShortcutHelp() {
    if (!helpOverlay) return;
    const modal = helpOverlay.modal;
    while (modal.firstChild) modal.removeChild(modal.firstChild);
    modal.setAttribute("aria-label", t("html.shortcuts"));
    modal.setAttribute("aria-labelledby", "zirc-shortcuts-help-title");

    const header = document.createElement("header");
    header.className = "zirc-help-header";
    const title = document.createElement("h2");
    title.id = "zirc-shortcuts-help-title";
    title.className = "zirc-help-title";
    title.textContent = t("html.shortcuts");
    header.appendChild(title);
    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "zirc-icon-btn";
    closeBtn.setAttribute("aria-label", t("help.close"));
    closeBtn.title = t("help.close");
    closeBtn.textContent = "\u00d7";
    closeBtn.addEventListener("click", function () {
      closeShortcutsHelp(true);
    });
    header.appendChild(closeBtn);
    modal.appendChild(header);

    modal.appendChild(buildShortcutHelpTable());

    const hint = document.createElement("p");
    hint.className = "zirc-setting-hint";
    hint.textContent = t("shortcuts.help.hint");
    modal.appendChild(hint);
  }

  function closeShortcutsHelp(restoreFocus) {
    if (!helpOverlay) return;
    if (helpOverlay.keydownHandler) {
      document.removeEventListener("keydown", helpOverlay.keydownHandler, true);
    }
    if (helpOverlay.backdrop && helpOverlay.backdrop.parentNode) {
      helpOverlay.backdrop.parentNode.removeChild(helpOverlay.backdrop);
    }
    const target = helpOverlay.lastFocused;
    helpOverlay = null;
    if (restoreFocus !== false && target && typeof target.focus === "function") {
      try {
        target.focus();
      } catch (_err) {
        // Focus restoration is best-effort.
      }
    }
  }

  function openShortcutsHelp() {
    if (activeModal) closeQuickSwitcher(false);
    if (helpOverlay) closeShortcutsHelp(false);
    const lastFocused = document.activeElement;
    const backdrop = document.createElement("div");
    backdrop.className = "zirc-modal-backdrop";
    const modal = document.createElement("section");
    modal.className = "zirc-modal zirc-shortcuts-help";
    modal.setAttribute("role", "dialog");
    modal.setAttribute("aria-modal", "true");
    modal.setAttribute("aria-labelledby", "zirc-shortcuts-help-title");
    modal.tabIndex = -1;
    backdrop.appendChild(modal);

    const keydownHandler = function (ev) {
      if (!helpOverlay || !ev) return;
      if (ev.key === "Escape" || ev.key === "Esc") {
        ev.preventDefault();
        ev.stopPropagation();
        closeShortcutsHelp(true);
        return;
      }
      if (ev.key === "Tab") {
        ev.stopPropagation();
        const focusable = getFocusable(modal);
        if (focusable.length === 0) {
          ev.preventDefault();
          modal.focus();
          return;
        }
        const first = focusable[0];
        const last = focusable[focusable.length - 1];
        if (ev.shiftKey && (document.activeElement === first || !modal.contains(document.activeElement))) {
          ev.preventDefault();
          last.focus();
        } else if (!ev.shiftKey && (document.activeElement === last || !modal.contains(document.activeElement))) {
          ev.preventDefault();
          first.focus();
        }
      }
    };

    backdrop.addEventListener("click", function (ev) {
      if (ev && ev.target === backdrop) closeShortcutsHelp(true);
    });

    helpOverlay = {
      backdrop: backdrop,
      modal: modal,
      lastFocused: lastFocused,
      keydownHandler: keydownHandler,
    };
    document.body.appendChild(backdrop);
    renderShortcutHelp();
    document.addEventListener("keydown", keydownHandler, true);
    const closeBtn = modal.querySelector("button");
    if (closeBtn && typeof closeBtn.focus === "function") closeBtn.focus();
    else if (typeof modal.focus === "function") modal.focus();
    return true;
  }

  document.addEventListener("zirc:locale-changed", function () {
    if (activeSwitcher) {
      activeSwitcher.modal.setAttribute("aria-label", t("shortcuts.quick.aria"));
      activeSwitcher.input.placeholder = t("shortcuts.quick.placeholder");
      activeSwitcher.input.setAttribute("aria-label", t("shortcuts.quick.input_aria"));
      activeSwitcher.list.setAttribute("aria-label", t("shortcuts.quick.list_aria"));
      activeSwitcher.settingsItems = activeSwitcher.isStatic
        ? []
        : buildQuickSwitchSettingsItems();
      if (typeof activeSwitcher.render === "function") activeSwitcher.render();
    } else if (activeModal) {
      const modal = activeModal.querySelector(".zirc-quick-switcher");
      if (modal) {
        modal.setAttribute("aria-label", t("shortcuts.quick.aria"));
        const input = modal.querySelector("input");
        if (input) input.placeholder = t("shortcuts.quick.placeholder");
      }
    }
    if (helpOverlay) renderShortcutHelp();
  });

  // ---------------------------------------------------------------------------
  // Context-aware dispatch
  // ---------------------------------------------------------------------------

  const BUILTIN_ACTIONS = {
    openHelp: function () {
      openShortcutsHelp();
      return true;
    },
    pageUp: function () {
      return scrollTimeline(-1);
    },
    pageDown: function () {
      return scrollTimeline(1);
    },
  };

  let currentHandlers = {};
  let installedKeydown = null;

  function isSettingsOpen() {
    const settingsView = document.getElementById("settings-view");
    return Boolean(settingsView && !settingsView.hidden);
  }

  function hasBlockingOverlay() {
    if (typeof document.querySelector !== "function") return false;
    if (document.querySelector(".zirc-modal-backdrop")) return true;
    const onboarding = document.getElementById("onboarding-container");
    if (onboarding && !onboarding.hidden) return true;
    return false;
  }

  function isEditableTarget(target) {
    if (!target || typeof target !== "object") return false;
    const tag = typeof target.tagName === "string" ? target.tagName.toUpperCase() : "";
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
    if (target.isContentEditable === true) return true;
    if (typeof target.closest === "function") {
      try {
        if (target.closest('[contenteditable="true"]')) return true;
      } catch (_err) {
        // Non-DOM stubs have no closest(); fall through.
      }
    }
    return false;
  }

  function isPlainCombo(combination) {
    const parsed = parseCombination(combination);
    if (!parsed) return true;
    return !parsed.mods.ctrl && !parsed.mods.alt;
  }

  function scrollTimeline(direction) {
    if (isEditableTarget(document.activeElement)) return false;
    const scroller = document.getElementById("timeline-viewport");
    if (!scroller) return false;
    const height = typeof scroller.clientHeight === "number" && scroller.clientHeight > 0
      ? scroller.clientHeight
      : 400;
    const delta = Math.max(120, Math.round(height * 0.9)) * direction;
    if (typeof scroller.scrollBy === "function") {
      try {
        scroller.scrollBy({ top: delta, behavior: "auto" });
        return true;
      } catch (_err) {
        // Fall through to scrollTop.
      }
    }
    if (typeof scroller.scrollTop === "number") {
      scroller.scrollTop = Math.max(0, scroller.scrollTop + delta);
      return true;
    }
    return false;
  }

  function findGlobalEntry(combination) {
    for (const id of order) {
      const entry = registry.get(id);
      if (!entry || entry.context !== "global" || entry.passive || entry.delegated) continue;
      if (entry.keys === combination) return entry;
      if (entry.keys.indexOf("1..9") >= 0 && matchRangeDigit(entry.keys, combination)) {
        return entry;
      }
    }
    return null;
  }

  function installShortcuts(handlers) {
    currentHandlers = handlers && typeof handlers === "object" ? handlers : {};
    if (installedKeydown) {
      document.removeEventListener("keydown", installedKeydown);
      installedKeydown = null;
    }

    installedKeydown = function (ev) {
      if (!ev || ev.defaultPrevented) return;
      if (ev.isComposing) return;
      if (isSettingsOpen()) return;
      if (hasBlockingOverlay()) return;
      const combination = comboFromEvent(ev);
      if (!combination) return;
      const entry = findGlobalEntry(combination);
      if (!entry) return;

      const editable = isEditableTarget(ev.target) || isEditableTarget(document.activeElement);
      if (editable && isPlainCombo(combination)) {
        if (
          combination !== "Escape" &&
          combination !== "Shift+Escape" &&
          combination !== "Tab" &&
          combination !== "Shift+Tab"
        ) {
          return;
        }
      }

      let result;
      if (entry.id === "select_network") {
        const digit = matchRangeDigit(entry.keys, combination);
        const handler = currentHandlers.selectChannelIndex;
        if (typeof handler === "function" && digit) {
          result = handler(Number.parseInt(digit, 10), ev);
        }
      } else if (typeof entry.handler === "function") {
        result = entry.handler(ev, publicEntry(entry));
      } else if (typeof currentHandlers[entry.action] === "function") {
        result = currentHandlers[entry.action](ev, publicEntry(entry));
      } else if (typeof BUILTIN_ACTIONS[entry.action] === "function") {
        result = BUILTIN_ACTIONS[entry.action](ev, publicEntry(entry));
      } else {
        return;
      }
      if (result === false) return;
      if (entry.action !== "escape") ev.preventDefault();
    };

    document.addEventListener("keydown", installedKeydown);
  }

  window.zircShortcuts = Object.freeze({
    installShortcuts: installShortcuts,
    openQuickSwitcher: openQuickSwitcher,
    closeQuickSwitcher: closeQuickSwitcher,
    openShortcutsHelp: openShortcutsHelp,
    closeShortcutsHelp: closeShortcutsHelp,
    register: register,
    rebind: rebind,
    resetDefaults: resetDefaults,
    detectConflicts: detectConflicts,
    applyOverrides: applyOverrides,
    toOverrides: toOverrides,
    exportOverrides: exportOverrides,
    get: get,
    getAll: getAll,
    validateBinding: validateBinding,
    conflictWith: conflictWith,
    comboFromEvent: comboFromEvent,
    normalizeBinding: function (raw) {
      const validation = validateBinding(raw, null);
      return validation.ok ? validation.combination : null;
    },
    defaultBindings: function () {
      const map = {};
      for (const id of order) {
        const entry = registry.get(id);
        if (entry) map[id] = entry.defaultKeys;
      }
      return map;
    },
  });
})();
