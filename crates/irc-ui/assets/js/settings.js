// Settings screen (TASK-09.02): 8 categories, option search, live-apply and
// per-section reset. Uses only safe DOM APIs; no HTML string injection and no
// WebView storage (opaque origin, DECISIONS D5).
(function () {
  "use strict";

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }

  function shortcutsRegistry() {
    return window.zircShortcuts && typeof window.zircShortcuts === "object"
      ? window.zircShortcuts
      : null;
  }

  const DEBOUNCE_MS = 500;
  const SECTION_IDS = [
    "general",
    "appearance",
    "messages",
    "notifications",
    "shortcuts",
    "history",
    "privacy",
    "advanced",
  ];

  const SHORTCUT_DEFS = [
    { id: "quick_switch", keys: "Ctrl+K", contextKey: "global" },
    { id: "search", keys: "Ctrl+F", contextKey: "global" },
    { id: "toggle_sidebar", keys: "Ctrl+B", contextKey: "global" },
    { id: "toggle_context", keys: "Ctrl+U", contextKey: "global" },
    { id: "prev_channel", keys: "Alt+ArrowUp", contextKey: "global" },
    { id: "next_channel", keys: "Alt+ArrowDown", contextKey: "global" },
    { id: "prev_unread", keys: "Alt+Shift+ArrowUp", contextKey: "global" },
    { id: "next_unread", keys: "Alt+Shift+ArrowDown", contextKey: "global" },
    { id: "select_network", keys: "Alt+1..9", contextKey: "global" },
    { id: "zoom_in", keys: "Ctrl++", contextKey: "global" },
    { id: "zoom_out", keys: "Ctrl+-", contextKey: "global" },
    { id: "zoom_reset", keys: "Ctrl+0", contextKey: "global" },
    { id: "mark_all_read", keys: "Shift+Escape", contextKey: "global" },
    { id: "open_settings", keys: "Ctrl+,", contextKey: "global" },
    { id: "help", keys: "Ctrl+/", contextKey: "global" },
    { id: "escape", keys: "Escape", contextKey: "global" },
    { id: "jump_bottom", keys: "End", contextKey: "global" },
    { id: "page_up", keys: "PageUp", contextKey: "global" },
    { id: "page_down", keys: "PageDown", contextKey: "global" },
    { id: "tab_next", keys: "Tab", contextKey: "global", rebindable: false },
    { id: "tab_prev", keys: "Shift+Tab", contextKey: "global", rebindable: false },
    { id: "composer_send", keys: "Enter", contextKey: "composer", rebindable: false },
    { id: "composer_newline", keys: "Shift+Enter", contextKey: "composer", rebindable: false },
    { id: "composer_history_prev", keys: "ArrowUp", contextKey: "composer", rebindable: false },
    { id: "composer_history_next", keys: "ArrowDown", contextKey: "composer", rebindable: false },
    { id: "composer_complete", keys: "Tab", contextKey: "composer", rebindable: false },
    { id: "composer_escape", keys: "Escape", contextKey: "composer", rebindable: false },
    { id: "modal_escape", keys: "Escape", contextKey: "modal", rebindable: false },
    { id: "modal_tab_next", keys: "Tab", contextKey: "modal", rebindable: false },
    { id: "modal_tab_prev", keys: "Shift+Tab", contextKey: "modal", rebindable: false },
  ];

  function defaultView() {
    return {
      general: {
        language: "pl",
        close_to_tray: false,
        autostart: false,
        confirm_close: true,
        link_behavior: "browser",
      },
      appearance: {
        theme: "dark",
        density: "cozy",
        font_scale: 1.0,
        ui_font_size: 14,
        chat_font_size: 14,
        time_format: "24h",
        nick_colors: true,
        avatars: true,
        panel_visibility: "both",
        jumbo_emoji: true,
        emoji_style: "system",
        skin_tone: "none",
      },
      messages: {
        highlights: [],
        system_events: "smart",
        enter_mode: "enter-to-send",
        long_message_mode: "auto-split",
        mirc_colors: true,
        auto_ascii_emotes: false,
        show_nsfw_emotes: false,
        ignored: [],
        default_part: "",
        default_quit: "",
        caps: {
          echo_message: true,
          message_tags: true,
          chathistory: true,
          typing: true,
          draft_reply: true,
          draft_react: true,
          labeled_response: true,
          away_notify: true,
        },
      },
      notifications: {
        enabled: true,
        mentions_only: true,
        dm: true,
        sounds: true,
        dnd: false,
        badge: true,
        active_window_suppress: true,
      },
      shortcuts: { overrides: {} },
      history: {
        logging: true,
        retention_days: 30,
        per_network: {},
        export_format: "txt",
      },
      privacy: {
        proxy: null,
        tls_policy: "verify",
        previews: false,
        send_typing: true,
        sanitize: true,
        use_keyring: true,
      },
      advanced: { raw_log: false, log_level: "info" },
      servers: [],
      paths: { config_dir: "", data_dir: "", logs_dir: "", exports_dir: "" },
      keyring_available: false,
      keyring_warnings: [],
    };
  }

  function clone(value) {
    return JSON.parse(JSON.stringify(value));
  }

  function normalizeStringArray(value) {
    if (!Array.isArray(value)) return [];
    return value.filter((item) => typeof item === "string");
  }

  function foldIgnoreKey(value) {
    const text = String(value || "").trim();
    let out = "";
    for (const ch of text) {
      if (ch >= "A" && ch <= "Z") out += ch.toLowerCase();
      else if (ch === "[") out += "{";
      else if (ch === "]") out += "}";
      else if (ch === "\\") out += "|";
      else if (ch === "~") out += "^";
      else out += ch;
    }
    return out;
  }

  function ignorePatternMatchesSelf(pattern, nick) {
    const foldedPattern = foldIgnoreKey(pattern);
    const foldedNick = foldIgnoreKey(nick);
    if (!foldedPattern || !foldedNick) return false;
    if (foldedPattern.endsWith("*")) {
      return foldedNick.startsWith(foldedPattern.slice(0, -1));
    }
    return foldedPattern === foldedNick;
  }

  function validateIgnoredEntry(raw) {
    const value = String(raw || "").trim();
    if (!value) return t("settings.validation.required");
    if (/[\s\u0000-\u001F\u007F]/.test(value)) return t("settings.messages.ignored.invalid");
    const prefix = value.endsWith("*") ? value.slice(0, -1) : value;
    if (!prefix || prefix.indexOf("*") >= 0) return t("settings.messages.ignored.invalid");
    if (!/^[A-Za-z\[\]\\`_^{|}-][A-Za-z0-9\-\[\]\\`_^{|}]*$/.test(prefix)) {
      return t("settings.messages.ignored.invalid");
    }
    for (const nick of state.selfNicks) {
      if (ignorePatternMatchesSelf(value, nick)) {
        return t("settings.messages.ignored.self", { nick: nick });
      }
    }
    return "";
  }

  function normalizeView(raw) {
    const base = defaultView();
    if (!raw || typeof raw !== "object") return base;
    const general = Object.assign(base.general, raw.general || {});
    const appearance = Object.assign(base.appearance, raw.appearance || {});
    const messages = Object.assign(base.messages, raw.messages || {});
    messages.highlights = normalizeStringArray(messages.highlights);
    messages.ignored = normalizeStringArray(messages.ignored);
    messages.caps = Object.assign(
      defaultView().messages.caps,
      raw.messages && raw.messages.caps && typeof raw.messages.caps === "object"
        ? raw.messages.caps
        : {}
    );
    const notifications = Object.assign(base.notifications, raw.notifications || {});
    const shortcuts = Object.assign(base.shortcuts, raw.shortcuts || {});
    if (!shortcuts.overrides || typeof shortcuts.overrides !== "object") {
      shortcuts.overrides = {};
    }
    const history = Object.assign(base.history, raw.history || {});
    if (!history.per_network || typeof history.per_network !== "object") {
      history.per_network = {};
    }
    const privacy = Object.assign(base.privacy, raw.privacy || {});
    if (privacy.proxy && typeof privacy.proxy !== "object") privacy.proxy = null;
    const advanced = Object.assign(base.advanced, raw.advanced || {});
    base.general = general;
    base.appearance = appearance;
    base.messages = messages;
    base.notifications = notifications;
    base.shortcuts = shortcuts;
    base.history = history;
    base.privacy = privacy;
    base.advanced = advanced;
    base.servers = Array.isArray(raw.servers)
      ? raw.servers
          .filter((item) => item && typeof item === "object")
          .map((item) => ({
            profile_id: String(item.profile_id || ""),
            name: String(item.name || item.profile_id || ""),
            byte_limit:
              typeof item.byte_limit === "number" && Number.isFinite(item.byte_limit)
                ? Math.floor(item.byte_limit)
                : 400,
          }))
      : [];
    base.paths = Object.assign(base.paths, raw.paths || {});
    base.keyring_available = raw.keyring_available === true;
    base.keyring_warnings = normalizeStringArray(raw.keyring_warnings);
    return base;
  }

  const state = {
    isOpen: false,
    activeSection: "general",
    query: "",
    view: defaultView(),
    confirmed: defaultView(),
    trigger: null,
    dom: null,
    timers: new Map(),
    confirm: null,
    recordingAction: null,
    recordingListener: null,
    selectedServerId: null,
    searchIndex: [],
    lastResultCount: 0,
    selfNicks: [],
  };

  function emit(type, payload) {
    const detail = { type: type, payload: payload && typeof payload === "object" ? payload : {} };
    try {
      document.dispatchEvent(new CustomEvent("zirc:bridge-out", { detail: detail }));
    } catch (_err) {
      // Ignore DOM dispatch failures; bridge send below still matters.
    }
    if (typeof window.zircBridgeSend === "function") {
      try {
        window.zircBridgeSend(detail);
      } catch (_err) {
        // Bridge unavailable in static previews.
      }
    }
  }

  function sendPatch(patch) {
    emit("update_config", patch);
  }

  function schedulePatch(timerKey, patch) {
    const existing = state.timers.get(timerKey);
    if (existing) clearTimeout(existing.timer);
    const timer = setTimeout(function () {
      state.timers.delete(timerKey);
      if (!state.isOpen) return;
      sendPatch(patch);
    }, DEBOUNCE_MS);
    state.timers.set(timerKey, { timer: timer, patch: patch });
  }

  function flushPendingPatches() {
    if (state.timers.size === 0) return;
    const entries = Array.from(state.timers.values());
    state.timers.forEach((entry) => clearTimeout(entry.timer));
    state.timers.clear();
    for (const entry of entries) {
      sendPatch(entry.patch);
    }
  }

  function cancelScheduled(timerKey) {
    const existing = state.timers.get(timerKey);
    if (!existing) return;
    clearTimeout(existing.timer);
    state.timers.delete(timerKey);
  }

  function cancelAllScheduled() {
    state.timers.forEach((entry) => clearTimeout(entry.timer));
    state.timers.clear();
  }

  function sendPatchNow(timerKey, patch) {
    cancelScheduled(timerKey);
    sendPatch(patch);
  }

  function make(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function clearChildren(node) {
    while (node && node.firstChild) node.removeChild(node.firstChild);
  }

  function asId(value) {
    if (typeof value === "number" && Number.isFinite(value)) return String(value);
    if (typeof value === "string" && value.trim().length > 0) return value;
    return null;
  }

  function applySessionAppearance(view) {
    const appearance = window.zircAppearance;
    if (!appearance || typeof appearance !== "object") return;
    if (typeof appearance.applyTheme === "function") {
      try {
        appearance.applyTheme(view.appearance.theme);
      } catch (_err) {
        // Appearance APIs are best-effort; config remains authoritative.
      }
    }
    if (typeof appearance.setDensity === "function") {
      try {
        appearance.setDensity(view.appearance.density);
      } catch (_err) {
        // Ignore session-only appearance errors.
      }
    }
    if (typeof appearance.applyScale === "function") {
      try {
        appearance.applyScale(view.appearance.font_scale);
      } catch (_err) {
        // Ignore session-only appearance errors.
      }
    }
    if (typeof appearance.setLocale === "function") {
      try {
        appearance.setLocale(view.general.language);
      } catch (_err) {
        // Ignore locale errors.
      }
    }
  }

  function applySessionMessages(view) {
    const composer = window.zircComposer;
    if (composer && typeof composer === "object") {
      if (typeof composer.setEnterMode === "function") {
        try {
          composer.setEnterMode(view.messages.enter_mode);
        } catch (_err) {
          // Composer API is best-effort.
        }
      }
      if (typeof composer.setLongMessageMode === "function") {
        try {
          composer.setLongMessageMode(view.messages.long_message_mode);
        } catch (_err) {
          // Composer API is best-effort.
        }
      }
    }
    const commands = window.zircCommands;
    if (
      commands &&
      typeof commands === "object" &&
      typeof commands.setSystemEventsMode === "function"
    ) {
      try {
        commands.setSystemEventsMode(view.messages.system_events);
      } catch (_err) {
        // Chat view API is best-effort.
      }
    }
  }

  function sectionLabel(section) {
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

  // ---------------------------------------------------------------------------
  // Search index (labels/descriptions are getters so PL/EN re-render stays live)
  // ---------------------------------------------------------------------------

  function buildSearchIndex() {
    const entries = [];
    function add(section, id, label, desc) {
      entries.push({ section: section, id: id, label: label, desc: desc });
    }
    add(
      "general",
      "general-language",
      function () {
        return t("settings.general.language.label");
      },
      function () {
        return t("settings.general.language.desc");
      }
    );
    add(
      "general",
      "general-close-to-tray",
      function () {
        return t("settings.general.close_to_tray.label");
      },
      function () {
        return t("settings.general.close_to_tray.desc");
      }
    );
    add(
      "general",
      "general-autostart",
      function () {
        return t("settings.general.autostart.label");
      },
      function () {
        return t("settings.general.autostart.desc");
      }
    );
    add(
      "general",
      "general-confirm-close",
      function () {
        return t("settings.general.confirm_close.label");
      },
      function () {
        return t("settings.general.confirm_close.desc");
      }
    );
    add(
      "general",
      "general-link-behavior",
      function () {
        return t("settings.general.link_behavior.label");
      },
      function () {
        return t("settings.general.link_behavior.desc");
      }
    );

    add(
      "appearance",
      "appearance-theme",
      function () {
        return t("settings.appearance.theme.label");
      },
      function () {
        return t("settings.appearance.theme.desc");
      }
    );
    add(
      "appearance",
      "appearance-density",
      function () {
        return t("settings.appearance.density.label");
      },
      function () {
        return t("settings.appearance.density.desc");
      }
    );
    add(
      "appearance",
      "appearance-font-scale",
      function () {
        return t("settings.appearance.font_scale.label");
      },
      function () {
        return t("settings.appearance.font_scale.desc");
      }
    );
    add(
      "appearance",
      "appearance-ui-font-size",
      function () {
        return t("settings.appearance.ui_font_size.label");
      },
      function () {
        return t("settings.appearance.ui_font_size.desc");
      }
    );
    add(
      "appearance",
      "appearance-chat-font-size",
      function () {
        return t("settings.appearance.chat_font_size.label");
      },
      function () {
        return t("settings.appearance.chat_font_size.desc");
      }
    );
    add(
      "appearance",
      "appearance-time-format",
      function () {
        return t("settings.appearance.time_format.label");
      },
      function () {
        return t("settings.appearance.time_format.desc");
      }
    );
    add(
      "appearance",
      "appearance-nick-colors",
      function () {
        return t("settings.appearance.nick_colors.label");
      },
      function () {
        return t("settings.appearance.nick_colors.desc");
      }
    );
    add(
      "appearance",
      "appearance-avatars",
      function () {
        return t("settings.appearance.avatars.label");
      },
      function () {
        return t("settings.appearance.avatars.desc");
      }
    );
    add(
      "appearance",
      "appearance-jumbo-emoji",
      function () { return t("settings.appearance.jumbo_emoji.label"); },
      function () { return t("settings.appearance.jumbo_emoji.desc"); }
    );
    add(
      "appearance",
      "appearance-skin-tone",
      function () { return t("settings.appearance.skin_tone.label"); },
      function () { return t("settings.appearance.skin_tone.desc"); }
    );
    add(
      "appearance",
      "appearance-panel-visibility",
      function () {
        return t("settings.appearance.panel_visibility.label");
      },
      function () {
        return t("settings.appearance.panel_visibility.desc");
      }
    );

    add(
      "messages",
      "messages-enter-mode",
      function () {
        return t("settings.messages.enter_mode.label");
      },
      function () {
        return t("settings.messages.enter_mode.desc");
      }
    );
    add(
      "messages",
      "messages-long-message-mode",
      function () {
        return t("settings.messages.long_message_mode.label");
      },
      function () {
        return t("settings.messages.long_message_mode.desc");
      }
    );
    add(
      "messages",
      "messages-system-events",
      function () {
        return t("settings.messages.system_events.label");
      },
      function () {
        return t("settings.messages.system_events.desc");
      }
    );
    add(
      "messages",
      "messages-byte-limit",
      function () {
        return t("settings.messages.byte_limit.label");
      },
      function () {
        return t("settings.messages.byte_limit.desc");
      }
    );
    add(
      "messages",
      "messages-highlights",
      function () {
        return t("settings.messages.highlights.label");
      },
      function () {
        return t("settings.messages.highlights.desc");
      }
    );
    add(
      "messages",
      "messages-ignored",
      function () {
        return t("settings.messages.ignored.label");
      },
      function () {
        return t("settings.messages.ignored.desc");
      }
    );
    add(
      "messages",
      "messages-mirc-colors",
      function () {
        return t("settings.messages.mirc_colors.label");
      },
      function () {
        return t("settings.messages.mirc_colors.desc");
      }
    );
    add(
      "messages",
      "messages-auto-ascii-emotes",
      function () { return t("settings.messages.auto_ascii_emotes.label"); },
      function () { return t("settings.messages.auto_ascii_emotes.desc"); }
    );
    add(
      "messages",
      "messages-show-nsfw-emotes",
      function () { return t("settings.messages.show_nsfw_emotes.label"); },
      function () { return t("settings.messages.show_nsfw_emotes.desc"); }
    );
    add(
      "messages",
      "messages-default-part",
      function () {
        return t("settings.messages.default_part.label");
      },
      function () {
        return t("settings.messages.default_part.desc");
      }
    );
    add(
      "messages",
      "messages-default-quit",
      function () {
        return t("settings.messages.default_quit.label");
      },
      function () {
        return t("settings.messages.default_quit.desc");
      }
    );
    add(
      "messages",
      "cap-echo-message",
      function () {
        return t("settings.messages.caps.echo_message.label");
      },
      function () {
        return t("settings.messages.caps.echo_message.desc");
      }
    );
    add(
      "messages",
      "cap-message-tags",
      function () {
        return t("settings.messages.caps.message_tags.label");
      },
      function () {
        return t("settings.messages.caps.message_tags.desc");
      }
    );
    add(
      "messages",
      "cap-chathistory",
      function () {
        return t("settings.messages.caps.chathistory.label");
      },
      function () {
        return t("settings.messages.caps.chathistory.desc");
      }
    );
    add(
      "messages",
      "cap-typing",
      function () {
        return t("settings.messages.caps.typing.label");
      },
      function () {
        return t("settings.messages.caps.typing.desc");
      }
    );
    add(
      "messages",
      "cap-draft-reply",
      function () {
        return t("settings.messages.caps.draft_reply.label");
      },
      function () {
        return t("settings.messages.caps.draft_reply.desc");
      }
    );
    add(
      "messages",
      "cap-draft-react",
      function () {
        return t("settings.messages.caps.draft_react.label");
      },
      function () {
        return t("settings.messages.caps.draft_react.desc");
      }
    );
    add(
      "messages",
      "cap-labeled-response",
      function () {
        return t("settings.messages.caps.labeled_response.label");
      },
      function () {
        return t("settings.messages.caps.labeled_response.desc");
      }
    );
    add(
      "messages",
      "cap-away-notify",
      function () {
        return t("settings.messages.caps.away_notify.label");
      },
      function () {
        return t("settings.messages.caps.away_notify.desc");
      }
    );

    add(
      "notifications",
      "notifications-enabled",
      function () {
        return t("settings.notifications.enabled.label");
      },
      function () {
        return t("settings.notifications.enabled.desc");
      }
    );
    add(
      "notifications",
      "notifications-mentions-only",
      function () {
        return t("settings.notifications.mentions_only.label");
      },
      function () {
        return t("settings.notifications.mentions_only.desc");
      }
    );
    add(
      "notifications",
      "notifications-dm",
      function () {
        return t("settings.notifications.dm.label");
      },
      function () {
        return t("settings.notifications.dm.desc");
      }
    );
    add(
      "notifications",
      "notifications-sounds",
      function () {
        return t("settings.notifications.sounds.label");
      },
      function () {
        return t("settings.notifications.sounds.desc");
      }
    );
    add(
      "notifications",
      "notifications-dnd",
      function () {
        return t("settings.notifications.dnd.label");
      },
      function () {
        return t("settings.notifications.dnd.desc");
      }
    );
    add(
      "notifications",
      "notifications-badge",
      function () {
        return t("settings.notifications.badge.label");
      },
      function () {
        return t("settings.notifications.badge.desc");
      }
    );
    add(
      "notifications",
      "notifications-active-window",
      function () {
        return t("settings.notifications.active_window_suppress.label");
      },
      function () {
        return t("settings.notifications.active_window_suppress.desc");
      }
    );

    add(
      "shortcuts",
      "shortcuts-table",
      function () {
        return t("settings.shortcuts.label");
      },
      function () {
        return t("settings.shortcuts.desc");
      }
    );

    add(
      "history",
      "history-logging",
      function () {
        return t("settings.history.logging.label");
      },
      function () {
        return t("settings.history.logging.desc");
      }
    );
    add(
      "history",
      "history-retention",
      function () {
        return t("settings.history.retention.label");
      },
      function () {
        return t("settings.history.retention.desc");
      }
    );
    add(
      "history",
      "history-per-network",
      function () {
        return t("settings.history.per_network.label");
      },
      function () {
        return t("settings.history.per_network.desc");
      }
    );
    add(
      "history",
      "history-export-format",
      function () {
        return t("settings.history.export_format.label");
      },
      function () {
        return t("settings.history.export_format.desc");
      }
    );
    add(
      "history",
      "history-export-channel",
      function () {
        return t("settings.history.export.label");
      },
      function () {
        return t("settings.history.export.desc");
      }
    );
    add(
      "history",
      "history-clear",
      function () {
        return t("settings.history.clear.label");
      },
      function () {
        return t("settings.history.clear.desc");
      }
    );
    add(
      "history",
      "history-keyring",
      function () {
        return t("settings.history.keyring.label");
      },
      function () {
        return t("settings.history.keyring.desc");
      }
    );

    add(
      "privacy",
      "privacy-proxy",
      function () {
        return t("settings.privacy.proxy.label");
      },
      function () {
        return t("settings.privacy.proxy.desc");
      }
    );
    add(
      "privacy",
      "privacy-tls-policy",
      function () {
        return t("settings.privacy.tls_policy.label");
      },
      function () {
        return t("settings.privacy.tls_policy.desc");
      }
    );
    add(
      "privacy",
      "privacy-previews",
      function () {
        return t("settings.privacy.previews.label");
      },
      function () {
        return t("settings.privacy.previews.desc");
      }
    );
    add(
      "privacy",
      "privacy-send-typing",
      function () {
        return t("settings.privacy.send_typing.label");
      },
      function () {
        return t("settings.privacy.send_typing.desc");
      }
    );
    add(
      "privacy",
      "privacy-sanitize",
      function () {
        return t("settings.privacy.sanitize.label");
      },
      function () {
        return t("settings.privacy.sanitize.desc");
      }
    );
    add(
      "privacy",
      "privacy-ignored",
      function () {
        return t("settings.messages.ignored.label");
      },
      function () {
        return t("settings.messages.ignored.desc");
      }
    );
    add(
      "privacy",
      "privacy-use-keyring",
      function () {
        return t("settings.privacy.use_keyring.label");
      },
      function () {
        return t("settings.privacy.use_keyring.desc");
      }
    );

    add(
      "advanced",
      "advanced-raw-log",
      function () {
        return t("settings.advanced.raw_log.label");
      },
      function () {
        return t("settings.advanced.raw_log.desc");
      }
    );
    add(
      "advanced",
      "advanced-raw-log-open",
      function () {
        return t("settings.advanced.raw_log.open_label");
      },
      function () {
        return t("settings.advanced.raw_log.open_desc");
      }
    );
    add(
      "advanced",
      "advanced-log-level",
      function () {
        return t("settings.advanced.log_level.label");
      },
      function () {
        return t("settings.advanced.log_level.desc");
      }
    );
    add(
      "advanced",
      "advanced-export-config",
      function () {
        return t("settings.advanced.export_config.label");
      },
      function () {
        return t("settings.advanced.export_config.desc");
      }
    );
    add(
      "advanced",
      "advanced-import-config",
      function () {
        return t("settings.advanced.import_config.label");
      },
      function () {
        return t("settings.advanced.import_config.desc");
      }
    );
    add(
      "advanced",
      "advanced-reset-ui",
      function () {
        return t("settings.advanced.reset_ui.label");
      },
      function () {
        return t("settings.advanced.reset_ui.desc");
      }
    );
    add(
      "advanced",
      "advanced-reset-all",
      function () {
        return t("settings.advanced.reset_all.label");
      },
      function () {
        return t("settings.advanced.reset_all.desc");
      }
    );
    return entries;
  }

  // ---------------------------------------------------------------------------
  // DOM builders
  // ---------------------------------------------------------------------------

  function createRow(id, labelText, descText, control, labelForId) {
    const row = make("div", "zirc-setting-row");
    row.setAttribute("data-setting-id", id);
    const textWrap = make("div", "zirc-setting-text");
    const label = make("label", "zirc-setting-label", labelText);
    label.id = id + "-label";
    if (labelForId) label.setAttribute("for", labelForId);
    const desc = make("p", "zirc-setting-desc", descText);
    desc.id = id + "-desc";
    textWrap.appendChild(label);
    textWrap.appendChild(desc);
    const controlWrap = make("div", "zirc-setting-control");
    if (control) controlWrap.appendChild(control);
    row.appendChild(textWrap);
    row.appendChild(controlWrap);
    return { row: row, label: label, desc: desc, controlWrap: controlWrap };
  }

  function linkControl(control, rowInfo, controlId) {
    if (!control || !rowInfo) return;
    if (controlId) control.id = controlId;
    control.setAttribute("aria-describedby", rowInfo.desc.id);
    if (control.tagName === "DIV" || control.tagName === "FIELDSET") {
      control.setAttribute("role", "group");
      control.setAttribute("aria-labelledby", rowInfo.label.id);
    }
  }

  function createToggle(id, checked, onChange, opts) {
    const input = make("input", "zirc-toggle");
    input.type = "checkbox";
    input.id = id;
    input.setAttribute("role", "switch");
    input.checked = Boolean(checked);
    input.disabled = Boolean(opts && opts.disabled);
    if (opts && opts.ariaCheckedThreshold !== undefined) {
      // Native checkbox exposes aria-checked through the checked property.
    }
    input.addEventListener("change", function () {
      if (input.disabled) return;
      input.setAttribute("aria-checked", input.checked ? "true" : "false");
      onChange(input.checked);
    });
    input.setAttribute("aria-checked", input.checked ? "true" : "false");
    return input;
  }

  function createSelect(id, value, options, onChange, disabled) {
    const select = make("select", "zirc-input zirc-select");
    select.id = id;
    for (const option of options) {
      const opt = document.createElement("option");
      opt.value = option.value;
      opt.textContent = option.label();
      if (option.value === value) opt.selected = true;
      select.appendChild(opt);
    }
    select.disabled = Boolean(disabled);
    select.addEventListener("change", function () {
      if (select.disabled) return;
      onChange(select.value);
    });
    return select;
  }

  function setControlInvalid(control, errorEl, message) {
    if (!control || !errorEl) return;
    if (message) {
      control.classList.add("is-invalid");
      control.setAttribute("aria-invalid", "true");
      errorEl.textContent = message;
      errorEl.hidden = false;
    } else {
      control.classList.remove("is-invalid");
      control.removeAttribute("aria-invalid");
      errorEl.textContent = "";
      errorEl.hidden = true;
    }
  }

  function attachErrorToRow(rowInfo) {
    const errorEl = make("p", "zirc-setting-error");
    errorEl.id = rowInfo.row.getAttribute("data-setting-id") + "-error";
    errorEl.setAttribute("role", "alert");
    errorEl.hidden = true;
    rowInfo.row.firstChild.appendChild(errorEl);
    if (rowInfo.controlWrap.firstChild) {
      const control = rowInfo.controlWrap.firstChild;
      const describedBy = control.getAttribute("aria-describedby") || "";
      control.setAttribute(
        "aria-describedby",
        (describedBy ? describedBy + " " : "") + errorEl.id
      );
    }
    return errorEl;
  }

  function createNumberInput(id, value, min, max, onChange) {
    const input = make("input", "zirc-input zirc-setting-input");
    input.type = "number";
    input.id = id;
    input.min = String(min);
    input.max = String(max);
    input.step = "1";
    input.value = String(value);
    return {
      control: input,
      bind: function (errorEl) {
        function validate() {
          const raw = input.value.trim();
          const parsed = Number(raw);
          if (raw.length === 0 || !Number.isFinite(parsed) || !Number.isInteger(parsed)) {
            setControlInvalid(input, errorEl, t("settings.validation.invalid_number"));
            return null;
          }
          if (parsed < min || parsed > max) {
            setControlInvalid(
              input,
              errorEl,
              t("settings.validation.range", { min: min, max: max })
            );
            return null;
          }
          setControlInvalid(input, errorEl, "");
          return parsed;
        }
        input.addEventListener("input", function () {
          const parsed = validate();
          if (parsed === null) return;
          onChange(parsed);
        });
        input.addEventListener("blur", validate);
      },
    };
  }

  function createTextInput(id, value, maxLength, onChange, onDebounced) {
    const input = make("input", "zirc-input zirc-setting-input");
    input.type = "text";
    input.id = id;
    input.maxLength = maxLength;
    input.value = String(value || "");
    return {
      control: input,
      bind: function (errorEl) {
        input.addEventListener("input", function () {
          const raw = input.value;
          if (raw.length > maxLength) {
            setControlInvalid(
              input,
              errorEl,
              t("settings.validation.max_length", { max: maxLength })
            );
            return;
          }
          if (raw.indexOf("\n") >= 0 || raw.indexOf("\r") >= 0) {
            setControlInvalid(input, errorEl, t("settings.validation.single_line"));
            return;
          }
          setControlInvalid(input, errorEl, "");
          if (onDebounced) onDebounced(raw);
          else onChange(raw);
        });
      },
    };
  }

  function option(value, labelFn) {
    return { value: value, label: labelFn };
  }

  // ---------------------------------------------------------------------------
  // Section renderers
  // ---------------------------------------------------------------------------

  function appendToggle(container, opts) {
    const rowInfo = createRow(opts.id, opts.label(), opts.desc(), null, opts.id);
    const toggle = createToggle(opts.id, opts.value, opts.onChange, { disabled: opts.disabled });
    rowInfo.controlWrap.appendChild(toggle);
    rowInfo.label.setAttribute("for", opts.id);
    linkControl(toggle, rowInfo, opts.id);
    if (opts.hint) {
      const hint = make("p", "zirc-setting-desc", opts.hint());
      hint.id = opts.id + "-hint";
      rowInfo.row.firstChild.appendChild(hint);
      toggle.setAttribute(
        "aria-describedby",
        toggle.getAttribute("aria-describedby") + " " + hint.id
      );
    }
    if (opts.warning) {
      const warningClass = opts.warningClass
        ? "zirc-setting-warning " + opts.warningClass
        : "zirc-setting-warning";
      const warning = make("p", warningClass, opts.warning());
      rowInfo.row.firstChild.appendChild(warning);
    }
    container.appendChild(rowInfo.row);
    return { rowInfo: rowInfo, toggle: toggle };
  }

  function appendSelect(container, opts) {
    const rowInfo = createRow(opts.id, opts.label(), opts.desc(), null, opts.id);
    const select = createSelect(opts.id, opts.value, opts.options, opts.onChange, opts.disabled);
    rowInfo.controlWrap.appendChild(select);
    rowInfo.label.setAttribute("for", opts.id);
    linkControl(select, rowInfo, opts.id);
    if (opts.hint) {
      const hint = make("p", "zirc-setting-desc", opts.hint());
      hint.id = opts.id + "-hint";
      rowInfo.row.firstChild.appendChild(hint);
      select.setAttribute(
        "aria-describedby",
        select.getAttribute("aria-describedby") + " " + hint.id
      );
    }
    container.appendChild(rowInfo.row);
    return { rowInfo: rowInfo, select: select };
  }

  function renderSectionHeader(panel, section) {
    const header = make("div", "zirc-settings-section-header");
    const title = make("h3", "zirc-settings-section-title", sectionLabel(section));
    header.appendChild(title);
    const actions = make("div", "zirc-settings-section-actions");
    const resetBtn = make("button", "zirc-btn-secondary zirc-settings-reset", t("settings.reset_section"));
    resetBtn.type = "button";
    resetBtn.addEventListener("click", function () {
      requestResetSection(section, resetBtn);
    });
    actions.appendChild(resetBtn);
    header.appendChild(actions);
    panel.appendChild(header);
  }

  function renderGeneral(panel) {
    const view = state.view;
    appendSelect(panel, {
      id: "general-language",
      label: function () {
        return t("settings.general.language.label");
      },
      desc: function () {
        return t("settings.general.language.desc");
      },
      value: view.general.language,
      options: [
        option("pl", function () {
          return t("settings.language.pl");
        }),
        option("en", function () {
          return t("settings.language.en");
        }),
      ],
      onChange: function (value) {
        view.general.language = value;
        applySessionAppearance(view);
        const commands = window.zircCommands;
        if (commands && typeof commands.setLanguage === "function") {
          commands.setLanguage(value);
        } else {
          sendPatch({ general: { language: value } });
        }
      },
    });
    appendToggle(panel, {
      id: "general-close-to-tray",
      label: function () {
        return t("settings.general.close_to_tray.label");
      },
      desc: function () {
        return t("settings.general.close_to_tray.desc");
      },
      value: view.general.close_to_tray,
      onChange: function (value) {
        view.general.close_to_tray = value;
        sendPatch({ general: { close_to_tray: value } });
      },
    });
    appendToggle(panel, {
      id: "general-autostart",
      label: function () {
        return t("settings.general.autostart.label");
      },
      desc: function () {
        return t("settings.general.autostart.desc");
      },
      value: view.general.autostart,
      onChange: function (value) {
        view.general.autostart = value;
        sendPatch({ general: { autostart: value } });
      },
    });
    appendToggle(panel, {
      id: "general-confirm-close",
      label: function () {
        return t("settings.general.confirm_close.label");
      },
      desc: function () {
        return t("settings.general.confirm_close.desc");
      },
      value: view.general.confirm_close,
      onChange: function (value) {
        view.general.confirm_close = value;
        sendPatch({ general: { confirm_close: value } });
      },
    });
    appendSelect(panel, {
      id: "general-link-behavior",
      label: function () {
        return t("settings.general.link_behavior.label");
      },
      desc: function () {
        return t("settings.general.link_behavior.desc");
      },
      value: view.general.link_behavior,
      options: [
        option("browser", function () {
          return t("settings.link.browser");
        }),
        option("in-app", function () {
          return t("settings.link.in_app");
        }),
        option("copy", function () {
          return t("settings.link.copy");
        }),
      ],
      onChange: function (value) {
        view.general.link_behavior = value;
        sendPatch({ general: { link_behavior: value } });
      },
    });
  }

  function renderAppearance(panel) {
    const view = state.view;
    appendSelect(panel, {
      id: "appearance-theme",
      label: function () {
        return t("settings.appearance.theme.label");
      },
      desc: function () {
        return t("settings.appearance.theme.desc");
      },
      value: view.appearance.theme,
      options: [
        option("dark", function () {
          return t("settings.theme.dark");
        }),
        option("light", function () {
          return t("settings.theme.light");
        }),
        option("slate", function () {
          return t("settings.theme.slate");
        }),
        option("high-contrast", function () {
          return t("settings.theme.high_contrast");
        }),
        option("system", function () {
          return t("settings.theme.system");
        }),
      ],
      onChange: function (value) {
        view.appearance.theme = value;
        applySessionAppearance(view);
        sendPatch({ appearance: { theme: value } });
      },
    });
    appendSelect(panel, {
      id: "appearance-density",
      label: function () {
        return t("settings.appearance.density.label");
      },
      desc: function () {
        return t("settings.appearance.density.desc");
      },
      value: view.appearance.density,
      options: [
        option("cozy", function () {
          return t("settings.density.cozy");
        }),
        option("compact", function () {
          return t("settings.density.compact");
        }),
        option("classic", function () {
          return t("settings.density.classic");
        }),
      ],
      onChange: function (value) {
        view.appearance.density = value;
        applySessionAppearance(view);
        sendPatch({ appearance: { density: value } });
      },
    });
    renderFontScale(panel, view);
    renderAppearanceSizes(panel, view);
    appendSelect(panel, {
      id: "appearance-time-format",
      label: function () {
        return t("settings.appearance.time_format.label");
      },
      desc: function () {
        return t("settings.appearance.time_format.desc");
      },
      value: view.appearance.time_format,
      options: [
        option("24h", function () {
          return t("settings.time_format.24h");
        }),
        option("12h", function () {
          return t("settings.time_format.12h");
        }),
      ],
      onChange: function (value) {
        view.appearance.time_format = value;
        sendPatch({ appearance: { time_format: value } });
      },
    });
    appendToggle(panel, {
      id: "appearance-nick-colors",
      label: function () {
        return t("settings.appearance.nick_colors.label");
      },
      desc: function () {
        return t("settings.appearance.nick_colors.desc");
      },
      value: view.appearance.nick_colors,
      onChange: function (value) {
        view.appearance.nick_colors = value;
        sendPatch({ appearance: { nick_colors: value } });
      },
    });
    appendToggle(panel, {
      id: "appearance-avatars",
      label: function () {
        return t("settings.appearance.avatars.label");
      },
      desc: function () {
        return t("settings.appearance.avatars.desc");
      },
      value: view.appearance.avatars,
      onChange: function (value) {
        view.appearance.avatars = value;
        sendPatch({ appearance: { avatars: value } });
      },
    });
    appendToggle(panel, {
      id: "appearance-jumbo-emoji",
      label: function () { return t("settings.appearance.jumbo_emoji.label"); },
      desc: function () { return t("settings.appearance.jumbo_emoji.desc"); },
      value: view.appearance.jumbo_emoji,
      onChange: function (value) {
        view.appearance.jumbo_emoji = value;
        sendPatch({ appearance: { jumbo_emoji: value } });
        if (window.zircEmoji && typeof window.zircEmoji.setOptions === "function") {
          window.zircEmoji.setOptions({ jumbo: value });
        }
      },
    });
    appendSelect(panel, {
      id: "appearance-skin-tone",
      label: function () { return t("settings.appearance.skin_tone.label"); },
      desc: function () { return t("settings.appearance.skin_tone.desc"); },
      value: view.appearance.skin_tone,
      options: [
        option("none", function () { return t("settings.skin.none"); }),
        option("light", function () { return t("settings.skin.light"); }),
        option("medium-light", function () { return t("settings.skin.medium_light"); }),
        option("medium", function () { return t("settings.skin.medium"); }),
        option("medium-dark", function () { return t("settings.skin.medium_dark"); }),
        option("dark", function () { return t("settings.skin.dark"); }),
      ],
      onChange: function (value) {
        view.appearance.skin_tone = value;
        sendPatch({ appearance: { skin_tone: value } });
      },
    });
    appendSelect(panel, {
      id: "appearance-panel-visibility",
      label: function () {
        return t("settings.appearance.panel_visibility.label");
      },
      desc: function () {
        return t("settings.appearance.panel_visibility.desc");
      },
      value: view.appearance.panel_visibility,
      options: [
        option("both", function () {
          return t("settings.panel.both");
        }),
        option("sidebar", function () {
          return t("settings.panel.sidebar");
        }),
        option("chat", function () {
          return t("settings.panel.chat");
        }),
      ],
      onChange: function (value) {
        view.appearance.panel_visibility = value;
        sendPatch({ appearance: { panel_visibility: value } });
      },
    });
  }

  function renderFontScale(panel, view) {
    const rowInfo = createRow(
      "appearance-font-scale",
      t("settings.appearance.font_scale.label"),
      t("settings.appearance.font_scale.desc"),
      null,
      "appearance-font-scale"
    );
    rowInfo.label.setAttribute("for", "appearance-font-scale");
    const wrap = make("div", "zirc-setting-slider-wrap");
    const slider = make("input", "zirc-slider");
    slider.type = "range";
    slider.id = "appearance-font-scale";
    slider.min = "0.75";
    slider.max = "2";
    slider.step = "0.05";
    slider.value = String(view.appearance.font_scale);
    const valueEl = make("output", "zirc-slider-value", Number(view.appearance.font_scale).toFixed(2));
    valueEl.setAttribute("for", "appearance-font-scale");
    slider.setAttribute("aria-valuetext", t("settings.value.percent", {
      value: Math.round(Number(view.appearance.font_scale) * 100),
    }));
    slider.addEventListener("input", function () {
      const parsed = Number(slider.value);
      if (!Number.isFinite(parsed)) return;
      valueEl.textContent = parsed.toFixed(2);
      slider.setAttribute("aria-valuetext", t("settings.value.percent", {
        value: Math.round(parsed * 100),
      }));
      view.appearance.font_scale = parsed;
      applySessionAppearance(view);
      schedulePatch("appearance.font_scale", { appearance: { font_scale: parsed } });
    });
    wrap.appendChild(slider);
    wrap.appendChild(valueEl);
    rowInfo.controlWrap.appendChild(wrap);
    linkControl(slider, rowInfo, "appearance-font-scale");
    panel.appendChild(rowInfo.row);
  }

  function renderAppearanceSizes(panel, view) {
    const uiField = createNumberInput(
      "appearance-ui-font-size",
      view.appearance.ui_font_size,
      8,
      32,
      function (value) {
        view.appearance.ui_font_size = value;
        schedulePatch("appearance.ui_font_size", { appearance: { ui_font_size: value } });
      }
    );
    const uiRow = createRow(
      "appearance-ui-font-size",
      t("settings.appearance.ui_font_size.label"),
      t("settings.appearance.ui_font_size.desc"),
      uiField.control,
      "appearance-ui-font-size"
    );
    uiRow.label.setAttribute("for", "appearance-ui-font-size");
    linkControl(uiField.control, uiRow, "appearance-ui-font-size");
    const uiError = attachErrorToRow(uiRow);
    uiField.bind(uiError);
    panel.appendChild(uiRow.row);

    const chatField = createNumberInput(
      "appearance-chat-font-size",
      view.appearance.chat_font_size,
      8,
      32,
      function (value) {
        view.appearance.chat_font_size = value;
        schedulePatch("appearance.chat_font_size", { appearance: { chat_font_size: value } });
      }
    );
    const chatRow = createRow(
      "appearance-chat-font-size",
      t("settings.appearance.chat_font_size.label"),
      t("settings.appearance.chat_font_size.desc"),
      chatField.control,
      "appearance-chat-font-size"
    );
    chatRow.label.setAttribute("for", "appearance-chat-font-size");
    linkControl(chatField.control, chatRow, "appearance-chat-font-size");
    const chatError = attachErrorToRow(chatRow);
    chatField.bind(chatError);
    panel.appendChild(chatRow.row);
  }

  function renderListEditor(panel, opts) {
    const rowInfo = createRow(opts.id, opts.label(), opts.desc(), null, null);
    const editor = make("div", opts.editorClass || "zirc-list-editor");
    editor.setAttribute("role", "group");
    editor.setAttribute("aria-labelledby", rowInfo.label.id);
    editor.setAttribute("aria-describedby", rowInfo.desc.id);
    const errorEl = make("p", "zirc-setting-error");
    errorEl.id = opts.id + "-error";
    errorEl.setAttribute("role", "alert");
    errorEl.hidden = true;
    rowInfo.row.firstChild.appendChild(errorEl);
    const itemKey = opts.itemKey || function (value) { return value; };
    const itemClass = opts.itemClass || "zirc-list-item";

    function validateEntry(raw, list, index) {
      if (!raw) return t("settings.validation.required");
      if (raw.length > opts.maxItemLength) {
        return t("settings.validation.max_length", { max: opts.maxItemLength });
      }
      const key = itemKey(raw);
      for (let j = 0; j < list.length; j += 1) {
        if (j !== index && itemKey(list[j]) === key) {
          return t("settings.validation.duplicate");
        }
      }
      if (opts.validateItem) {
        const custom = opts.validateItem(raw, list, index);
        if (custom) return custom;
      }
      return "";
    }

    function renderRows() {
      const existing = Array.from(editor.querySelectorAll(".zirc-list-item"));
      for (const item of existing) editor.removeChild(item);
      const items = opts.getList();
      const addRow = editor.querySelector(".zirc-list-add-row");
      for (let i = 0; i < items.length; i += 1) {
        const itemRow = make("div", itemClass);
        const input = make("input", "zirc-input zirc-list-field");
        input.type = "text";
        input.value = items[i];
        input.maxLength = opts.maxItemLength;
        input.setAttribute("aria-label", opts.itemAriaLabel());
        input.addEventListener("input", function () {
          const list = opts.getList().slice();
          const raw = input.value.trim();
          const message = validateEntry(raw, list, i);
          if (message) {
            setControlInvalid(input, errorEl, message);
            return;
          }
          setControlInvalid(input, errorEl, "");
          list[i] = raw;
          opts.setList(list);
          schedulePatch(opts.id, opts.buildPatch(list));
        });
        const removeBtn = make("button", "zirc-icon-btn zirc-list-remove", "×");
        removeBtn.type = "button";
        removeBtn.setAttribute(
          "aria-label",
          t("settings.list.remove_aria", { value: items[i] })
        );
        removeBtn.addEventListener("click", function () {
          const removed = items[i];
          const list = opts.getList().slice();
          list.splice(i, 1);
          opts.setList(list);
          renderRows();
          sendPatchNow(opts.id, opts.buildPatch(list));
          if (opts.onItemRemoved) opts.onItemRemoved(removed);
          if (typeof addInput.focus === "function") addInput.focus();
        });
        itemRow.appendChild(input);
        itemRow.appendChild(removeBtn);
        editor.insertBefore(itemRow, addRow);
      }
    }

    const addRow = make("div", "zirc-list-add-row");
    const addInput = make("input", "zirc-input zirc-list-field");
    addInput.type = "text";
    addInput.placeholder = opts.placeholder();
    addInput.maxLength = opts.maxItemLength;
    addInput.setAttribute("aria-label", opts.addAriaLabel());
    const addBtn = make("button", "zirc-btn-secondary zirc-list-add", t("settings.list.add"));
    addBtn.type = "button";
    addBtn.addEventListener("click", function () {
      const raw = addInput.value.trim();
      const list = opts.getList().slice();
      if (!raw) {
        setControlInvalid(addInput, errorEl, t("settings.validation.required"));
        addInput.focus();
        return;
      }
      if (opts.maxItems && list.length >= opts.maxItems) {
        setControlInvalid(addInput, errorEl, t("settings.validation.list_full", { max: opts.maxItems }));
        addInput.focus();
        return;
      }
      const message = validateEntry(raw, list, -1);
      if (message) {
        setControlInvalid(addInput, errorEl, message);
        addInput.focus();
        return;
      }
      list.push(raw);
      opts.setList(list);
      setControlInvalid(addInput, errorEl, "");
      addInput.value = "";
      renderRows();
      sendPatchNow(opts.id, opts.buildPatch(list));
      if (opts.onItemAdded) opts.onItemAdded(raw);
    });
    addInput.addEventListener("keydown", function (ev) {
      if (ev.key === "Enter") {
        ev.preventDefault();
        addBtn.click();
      }
    });
    addRow.appendChild(addInput);
    addRow.appendChild(addBtn);
    editor.appendChild(addRow);
    renderRows();
    rowInfo.controlWrap.appendChild(editor);
    panel.appendChild(rowInfo.row);
  }

  function appendIgnoredListEditor(panel, id) {
    renderListEditor(panel, {
      id: id,
      editorClass: "zirc-list-editor zirc-ignored-list",
      itemClass: "zirc-list-item zirc-ignored-item",
      label: function () {
        return t("settings.messages.ignored.label");
      },
      desc: function () {
        return t("settings.messages.ignored.desc");
      },
      placeholder: function () {
        return t("settings.messages.ignored.placeholder");
      },
      itemAriaLabel: function () {
        return t("settings.messages.ignored.item_aria");
      },
      addAriaLabel: function () {
        return t("settings.messages.ignored.add_aria");
      },
      getList: function () {
        return state.view.messages.ignored;
      },
      setList: function (list) {
        state.view.messages.ignored = list;
      },
      buildPatch: function (list) {
        return { messages: { ignored: list } };
      },
      itemKey: foldIgnoreKey,
      validateItem: function (raw, list, index) {
        const invalid = validateIgnoredEntry(raw);
        if (invalid) return invalid;
        const pattern = foldIgnoreKey(raw);
        for (let i = 0; i < list.length; i += 1) {
          if (i !== index && foldIgnoreKey(list[i]) === pattern) {
            return t("settings.validation.duplicate");
          }
        }
        return "";
      },
      onItemAdded: function (value) {
        announceSettings(t("settings.messages.ignored.announce_added", { nick: value }));
      },
      onItemRemoved: function (value) {
        announceSettings(t("settings.messages.ignored.announce_removed", { nick: value }));
      },
      maxItemLength: 256,
      maxItems: 256,
    });
  }

  function renderMessages(panel) {
    const view = state.view;
    appendSelect(panel, {
      id: "messages-enter-mode",
      label: function () {
        return t("settings.messages.enter_mode.label");
      },
      desc: function () {
        return t("settings.messages.enter_mode.desc");
      },
      value: view.messages.enter_mode,
      options: [
        option("enter-to-send", function () {
          return t("settings.enter.enter_to_send");
        }),
        option("ctrl-enter-to-send", function () {
          return t("settings.enter.ctrl_enter_to_send");
        }),
      ],
      onChange: function (value) {
        view.messages.enter_mode = value;
        applySessionMessages(view);
        sendPatch({ messages: { enter_mode: value } });
      },
    });
    appendSelect(panel, {
      id: "messages-long-message-mode",
      label: function () {
        return t("settings.messages.long_message_mode.label");
      },
      desc: function () {
        return t("settings.messages.long_message_mode.desc");
      },
      value: view.messages.long_message_mode,
      options: [
        option("auto-split", function () {
          return t("settings.long_message.auto_split");
        }),
        option("block", function () {
          return t("settings.long_message.block");
        }),
      ],
      onChange: function (value) {
        view.messages.long_message_mode = value;
        applySessionMessages(view);
        sendPatch({ messages: { long_message_mode: value } });
      },
    });
    appendSelect(panel, {
      id: "messages-system-events",
      label: function () {
        return t("settings.messages.system_events.label");
      },
      desc: function () {
        return t("settings.messages.system_events.desc");
      },
      value: view.messages.system_events,
      options: [
        option("all", function () {
          return t("settings.system_events.all");
        }),
        option("smart", function () {
          return t("settings.system_events.smart");
        }),
        option("hidden", function () {
          return t("settings.system_events.hidden");
        }),
      ],
      onChange: function (value) {
        view.messages.system_events = value;
        applySessionMessages(view);
        sendPatch({ messages: { system_events: value } });
      },
    });
    renderByteLimit(panel, view);
    renderListEditor(panel, {
      id: "messages-highlights",
      label: function () {
        return t("settings.messages.highlights.label");
      },
      desc: function () {
        return t("settings.messages.highlights.desc");
      },
      placeholder: function () {
        return t("settings.messages.highlights.placeholder");
      },
      itemAriaLabel: function () {
        return t("settings.messages.highlights.item_aria");
      },
      addAriaLabel: function () {
        return t("settings.messages.highlights.add_aria");
      },
      getList: function () {
        return state.view.messages.highlights;
      },
      setList: function (list) {
        state.view.messages.highlights = list;
      },
      buildPatch: function (list) {
        return { messages: { highlights: list } };
      },
      maxItemLength: 256,
      maxItems: 128,
    });
    appendToggle(panel, {
      id: "messages-auto-ascii-emotes",
      label: function () { return t("settings.messages.auto_ascii_emotes.label"); },
      desc: function () { return t("settings.messages.auto_ascii_emotes.desc"); },
      value: view.messages.auto_ascii_emotes,
      onChange: function (value) {
        view.messages.auto_ascii_emotes = value;
        sendPatch({ messages: { auto_ascii_emotes: value } });
        if (window.zircEmoji && typeof window.zircEmoji.setOptions === "function") {
          window.zircEmoji.setOptions({ autoAscii: value });
        }
      },
    });
    appendToggle(panel, {
      id: "messages-show-nsfw-emotes",
      label: function () { return t("settings.messages.show_nsfw_emotes.label"); },
      desc: function () { return t("settings.messages.show_nsfw_emotes.desc"); },
      value: view.messages.show_nsfw_emotes,
      onChange: function (value) {
        view.messages.show_nsfw_emotes = value;
        sendPatch({ messages: { show_nsfw_emotes: value } });
        if (window.zircEmoji && typeof window.zircEmoji.setOptions === "function") {
          window.zircEmoji.setOptions({ showNsfw: value });
        }
      },
    });
    appendIgnoredListEditor(panel, "messages-ignored");
    appendToggle(panel, {
      id: "messages-mirc-colors",
      label: function () {
        return t("settings.messages.mirc_colors.label");
      },
      desc: function () {
        return t("settings.messages.mirc_colors.desc");
      },
      value: view.messages.mirc_colors,
      onChange: function (value) {
        view.messages.mirc_colors = value;
        sendPatch({ messages: { mirc_colors: value } });
      },
    });
    const partField = createTextInput(
      "messages-default-part",
      view.messages.default_part,
      1024,
      function (value) {
        view.messages.default_part = value;
        schedulePatch("messages.default_part", { messages: { default_part: value } });
      }
    );
    const partRow = createRow(
      "messages-default-part",
      t("settings.messages.default_part.label"),
      t("settings.messages.default_part.desc"),
      partField.control,
      "messages-default-part"
    );
    partRow.label.setAttribute("for", "messages-default-part");
    linkControl(partField.control, partRow, "messages-default-part");
    const partError = attachErrorToRow(partRow);
    partField.bind(partError);
    panel.appendChild(partRow.row);

    const quitField = createTextInput(
      "messages-default-quit",
      view.messages.default_quit,
      1024,
      function (value) {
        view.messages.default_quit = value;
        schedulePatch("messages.default_quit", { messages: { default_quit: value } });
      }
    );
    const quitRow = createRow(
      "messages-default-quit",
      t("settings.messages.default_quit.label"),
      t("settings.messages.default_quit.desc"),
      quitField.control,
      "messages-default-quit"
    );
    quitRow.label.setAttribute("for", "messages-default-quit");
    linkControl(quitField.control, quitRow, "messages-default-quit");
    const quitError = attachErrorToRow(quitRow);
    quitField.bind(quitError);
    panel.appendChild(quitRow.row);

    const capsTitle = make("h4", "zirc-settings-subtitle", t("settings.messages.caps_title"));
    panel.appendChild(capsTitle);
    const capRows = [
      ["echo_message", "cap-echo-message"],
      ["message_tags", "cap-message-tags"],
      ["chathistory", "cap-chathistory"],
      ["typing", "cap-typing"],
      ["draft_reply", "cap-draft-reply"],
      ["draft_react", "cap-draft-react"],
      ["labeled_response", "cap-labeled-response"],
      ["away_notify", "cap-away-notify"],
    ];
    for (const cap of capRows) {
      appendCapToggle(panel, view, cap[0], cap[1]);
    }
  }

  function appendCapToggle(panel, view, capKey, rowId) {
    const labels = {
      echo_message: function () {
        return t("settings.messages.caps.echo_message.label");
      },
      message_tags: function () {
        return t("settings.messages.caps.message_tags.label");
      },
      chathistory: function () {
        return t("settings.messages.caps.chathistory.label");
      },
      typing: function () {
        return t("settings.messages.caps.typing.label");
      },
      draft_reply: function () {
        return t("settings.messages.caps.draft_reply.label");
      },
      draft_react: function () {
        return t("settings.messages.caps.draft_react.label");
      },
      labeled_response: function () {
        return t("settings.messages.caps.labeled_response.label");
      },
      away_notify: function () {
        return t("settings.messages.caps.away_notify.label");
      },
    };
    const descs = {
      echo_message: function () {
        return t("settings.messages.caps.echo_message.desc");
      },
      message_tags: function () {
        return t("settings.messages.caps.message_tags.desc");
      },
      chathistory: function () {
        return t("settings.messages.caps.chathistory.desc");
      },
      typing: function () {
        return t("settings.messages.caps.typing.desc");
      },
      draft_reply: function () {
        return t("settings.messages.caps.draft_reply.desc");
      },
      draft_react: function () {
        return t("settings.messages.caps.draft_react.desc");
      },
      labeled_response: function () {
        return t("settings.messages.caps.labeled_response.desc");
      },
      away_notify: function () {
        return t("settings.messages.caps.away_notify.desc");
      },
    };
    appendToggle(panel, {
      id: rowId,
      label: labels[capKey],
      desc: descs[capKey],
      value: view.messages.caps[capKey],
      onChange: function (value) {
        view.messages.caps[capKey] = value;
        sendPatch({ messages: { caps: buildCapPatch(capKey, value) } });
        if (capKey === "typing") {
          const panelEl = state.dom && state.dom.panel;
          if (panelEl) renderContentPreservingFocus();
        }
      },
    });
  }

  function buildCapPatch(capKey, value) {
    const patch = {};
    patch[capKey] = value;
    return patch;
  }

  function renderByteLimit(panel, view) {
    const rowInfo = createRow(
      "messages-byte-limit",
      t("settings.messages.byte_limit.label"),
      t("settings.messages.byte_limit.desc"),
      null,
      null
    );
    const wrap = make("div", "zirc-setting-inline");
    const serverSelect = make("select", "zirc-input zirc-select zirc-setting-inline-select");
    serverSelect.setAttribute("aria-label", t("settings.messages.byte_limit.server_aria"));
    const servers = view.servers || [];
    if (servers.length === 0) {
      const emptyOpt = document.createElement("option");
      emptyOpt.value = "";
      emptyOpt.textContent = t("settings.messages.byte_limit.no_servers");
      serverSelect.appendChild(emptyOpt);
      serverSelect.disabled = true;
    } else {
      if (!state.selectedServerId || !servers.some((s) => s.profile_id === state.selectedServerId)) {
        state.selectedServerId = servers[0].profile_id;
      }
      for (const server of servers) {
        const opt = document.createElement("option");
        opt.value = server.profile_id;
        opt.textContent = server.name || server.profile_id;
        if (server.profile_id === state.selectedServerId) opt.selected = true;
        serverSelect.appendChild(opt);
      }
    }
    function selectedServer() {
      return servers.find((s) => s.profile_id === state.selectedServerId) || null;
    }
    const numberField = createNumberInput(
      "messages-byte-limit-input",
      selectedServer() ? selectedServer().byte_limit : 400,
      1,
      4096,
      function (value) {
        const server = selectedServer();
        if (!server) return;
        server.byte_limit = value;
        schedulePatch("messages.byte_limit", {
          servers: [{ id: server.profile_id, byte_limit: value }],
        });
      }
    );
    numberField.control.disabled = servers.length === 0;
    serverSelect.addEventListener("change", function () {
      state.selectedServerId = serverSelect.value;
      const server = selectedServer();
      if (!server) return;
      numberField.control.value = String(server.byte_limit);
      const errorEl = document.getElementById("messages-byte-limit-error");
      setControlInvalid(numberField.control, errorEl, "");
    });
    wrap.appendChild(serverSelect);
    wrap.appendChild(numberField.control);
    rowInfo.controlWrap.appendChild(wrap);
    linkControl(wrap, rowInfo, null);
    const errorEl = attachErrorToRow(rowInfo);
    rowInfo.controlWrap.firstChild.setAttribute("aria-describedby", rowInfo.desc.id + " " + errorEl.id);
    numberField.bind(errorEl);
    panel.appendChild(rowInfo.row);
  }

  function renderNotifications(panel) {
    const view = state.view;
    const hint = make("p", "zirc-setting-hint", t("settings.notifications.hint"));
    panel.appendChild(hint);
    appendToggle(panel, {
      id: "notifications-enabled",
      label: function () {
        return t("settings.notifications.enabled.label");
      },
      desc: function () {
        return t("settings.notifications.enabled.desc");
      },
      value: view.notifications.enabled,
      onChange: function (value) {
        view.notifications.enabled = value;
        sendPatch({ notifications: { enabled: value } });
      },
    });
    appendToggle(panel, {
      id: "notifications-mentions-only",
      label: function () {
        return t("settings.notifications.mentions_only.label");
      },
      desc: function () {
        return t("settings.notifications.mentions_only.desc");
      },
      value: view.notifications.mentions_only,
      onChange: function (value) {
        view.notifications.mentions_only = value;
        sendPatch({ notifications: { mentions_only: value } });
      },
    });
    appendToggle(panel, {
      id: "notifications-dm",
      label: function () {
        return t("settings.notifications.dm.label");
      },
      desc: function () {
        return t("settings.notifications.dm.desc");
      },
      value: view.notifications.dm,
      onChange: function (value) {
        view.notifications.dm = value;
        sendPatch({ notifications: { dm: value } });
      },
    });
    appendToggle(panel, {
      id: "notifications-sounds",
      label: function () {
        return t("settings.notifications.sounds.label");
      },
      desc: function () {
        return t("settings.notifications.sounds.desc");
      },
      value: view.notifications.sounds,
      onChange: function (value) {
        view.notifications.sounds = value;
        sendPatch({ notifications: { sounds: value } });
      },
    });
    appendToggle(panel, {
      id: "notifications-dnd",
      label: function () {
        return t("settings.notifications.dnd.label");
      },
      desc: function () {
        return t("settings.notifications.dnd.desc");
      },
      value: view.notifications.dnd,
      onChange: function (value) {
        view.notifications.dnd = value;
        const layout = window.zircLayout;
        if (layout && typeof layout.setDnd === "function") {
          layout.setDnd(value, { emit: false });
        }
        sendPatch({ notifications: { dnd: value } });
      },
    });
    appendToggle(panel, {
      id: "notifications-badge",
      label: function () {
        return t("settings.notifications.badge.label");
      },
      desc: function () {
        return t("settings.notifications.badge.desc");
      },
      value: view.notifications.badge,
      onChange: function (value) {
        view.notifications.badge = value;
        sendPatch({ notifications: { badge: value } });
      },
    });
    appendToggle(panel, {
      id: "notifications-active-window",
      label: function () {
        return t("settings.notifications.active_window_suppress.label");
      },
      desc: function () {
        return t("settings.notifications.active_window_suppress.desc");
      },
      value: view.notifications.active_window_suppress,
      onChange: function (value) {
        view.notifications.active_window_suppress = value;
        sendPatch({ notifications: { active_window_suppress: value } });
      },
    });
  }

  function shortcutLabel(actionId) {
    switch (actionId) {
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

  function shortcutContextLabel(context) {
    if (context === "composer") return t("settings.shortcuts.context.composer");
    if (context === "modal") return t("settings.shortcuts.context.modal");
    return t("settings.shortcuts.context.global");
  }

  function shortcutEntries() {
    const api = shortcutsRegistry();
    if (api && typeof api.getAll === "function") {
      const list = api.getAll();
      if (Array.isArray(list) && list.length > 0) return list;
    }
    return SHORTCUT_DEFS.map(function (def) {
      return {
        id: def.id,
        keys: def.keys,
        defaultKeys: def.keys,
        context: def.contextKey,
        label: shortcutLabel(def.id),
        rebindable: def.rebindable !== false,
      };
    });
  }

  function shortcutLabelForId(actionId) {
    const api = shortcutsRegistry();
    if (api && typeof api.get === "function") {
      const entry = api.get(actionId);
      if (entry && typeof entry.label === "string" && entry.label.length > 0) return entry.label;
    }
    return shortcutLabel(actionId);
  }

  function currentOverride(actionId) {
    const overrides = state.view.shortcuts.overrides;
    return overrides && typeof overrides[actionId] === "string" ? overrides[actionId] : "";
  }

  function effectiveShortcutKeys(actionId) {
    const api = shortcutsRegistry();
    if (api && typeof api.get === "function") {
      const entry = api.get(actionId);
      if (entry && typeof entry.keys === "string") return entry.keys;
    }
    const override = currentOverride(actionId);
    if (override) return override;
    const def = shortcutEntries().find((item) => item.id === actionId);
    return def ? (def.defaultKeys || def.keys || "") : "";
  }

  function findShortcutConflict(actionId, keys) {
    const api = shortcutsRegistry();
    if (api && typeof api.conflictWith === "function") {
      const conflict = api.conflictWith(actionId, keys);
      return conflict && conflict.id ? conflict.id : null;
    }
    const normalized = String(keys || "").trim().toLowerCase();
    if (!normalized) return null;
    for (const def of shortcutEntries()) {
      if (def.id === actionId) continue;
      if (effectiveShortcutKeys(def.id).trim().toLowerCase() === normalized) {
        return def.id;
      }
    }
    return null;
  }

  function syncOverridesFromRegistry(fallbackOverrides) {
    const api = shortcutsRegistry();
    if (api && typeof api.toOverrides === "function") {
      const map = api.toOverrides();
      return map && typeof map === "object" ? map : {};
    }
    return fallbackOverrides && typeof fallbackOverrides === "object" ? fallbackOverrides : {};
  }

  function saveShortcutOverride(actionId, keys) {
    const api = shortcutsRegistry();
    if (api && typeof api.rebind === "function") {
      const result = api.rebind(actionId, keys);
      if (!result || result.ok !== true) return result || { ok: false, reason: "invalid" };
      const overrides = syncOverridesFromRegistry(state.view.shortcuts.overrides);
      state.view.shortcuts.overrides = overrides;
      sendPatch({ shortcuts: { overrides: overrides } });
      return result;
    }
    const overrides = Object.assign({}, state.view.shortcuts.overrides || {});
    const def = shortcutEntries().find((item) => item.id === actionId);
    const defaultKeys = def ? def.defaultKeys || def.keys : "";
    if (defaultKeys && keys === defaultKeys) delete overrides[actionId];
    else overrides[actionId] = keys;
    state.view.shortcuts.overrides = overrides;
    sendPatch({ shortcuts: { overrides: overrides } });
    return { ok: true, id: actionId, keys: keys };
  }

  function resetShortcutOverride(actionId) {
    const api = shortcutsRegistry();
    if (api && typeof api.resetDefaults === "function") {
      const ok = api.resetDefaults(actionId);
      if (!ok) return false;
      const overrides = syncOverridesFromRegistry(state.view.shortcuts.overrides);
      state.view.shortcuts.overrides = overrides;
      sendPatch({ shortcuts: { overrides: overrides } });
      return true;
    }
    if (!currentOverride(actionId)) return false;
    const overrides = Object.assign({}, state.view.shortcuts.overrides || {});
    delete overrides[actionId];
    state.view.shortcuts.overrides = overrides;
    sendPatch({ shortcuts: { overrides: overrides } });
    return true;
  }

  function resetAllShortcutOverrides() {
    const api = shortcutsRegistry();
    if (api && typeof api.resetDefaults === "function") {
      api.resetDefaults();
      const overrides = syncOverridesFromRegistry({});
      state.view.shortcuts.overrides = overrides;
      sendPatch({ shortcuts: { overrides: overrides } });
      return;
    }
    state.view.shortcuts.overrides = {};
    sendPatch({ shortcuts: { overrides: {} } });
  }

  function renderShortcuts(panel) {
    const view = state.view;
    const defs = shortcutEntries();
    const intro = make("div", "zirc-settings-section-intro");
    const desc = make("p", "zirc-setting-desc", t("settings.shortcuts.desc"));
    intro.appendChild(desc);
    const resetAll = make(
      "button",
      "zirc-btn-secondary zirc-settings-reset",
      t("settings.shortcuts.reset_all")
    );
    resetAll.type = "button";
    resetAll.addEventListener("click", function () {
      requestConfirm(
        t("settings.shortcuts.reset_all_confirm"),
        resetAll,
        function () {
          resetAllShortcutOverrides();
          renderContentPreservingFocus();
        }
      );
    });
    intro.appendChild(resetAll);
    panel.appendChild(intro);

    const table = make("table", "zirc-shortcuts-table");
    table.setAttribute("aria-label", t("settings.shortcuts.table_aria"));
    const caption = make("caption", "sr-only", t("settings.shortcuts.table_aria"));
    table.appendChild(caption);

    const thead = document.createElement("thead");
    const headRow = document.createElement("tr");
    const headAction = make("th", "zirc-shortcuts-label", t("shortcuts.help.col_action"));
    headAction.scope = "col";
    const headKeys = make("th", "zirc-shortcuts-key", t("shortcuts.help.col_keys"));
    headKeys.scope = "col";
    const headContext = make("th", "zirc-shortcuts-context", t("shortcuts.help.col_context"));
    headContext.scope = "col";
    const headActions = make("th", "zirc-shortcuts-actions", t("settings.shortcuts.col_actions"));
    headActions.scope = "col";
    headRow.appendChild(headAction);
    headRow.appendChild(headKeys);
    headRow.appendChild(headContext);
    headRow.appendChild(headActions);
    thead.appendChild(headRow);
    table.appendChild(thead);

    const tbody = document.createElement("tbody");
    for (const def of defs) {
      const label = typeof def.label === "string" && def.label.length > 0 ? def.label : shortcutLabel(def.id);
      const tr = document.createElement("tr");
      tr.className = "zirc-shortcuts-row";
      tr.setAttribute("data-setting-id", "shortcut-" + def.id);
      const labelCell = make("th", "zirc-shortcuts-label", label);
      labelCell.scope = "row";
      const keyCell = make("td", "zirc-shortcuts-key");
      const keys = effectiveShortcutKeys(def.id);
      const conflictId = findShortcutConflict(def.id, keys);
      const kbd = make("kbd", "zirc-shortcuts-kbd", keys);
      keyCell.appendChild(kbd);
      const contextCell = make(
        "td",
        "zirc-shortcuts-context",
        shortcutContextLabel(def.context || def.contextKey)
      );
      const actionsCell = make("td", "zirc-shortcuts-actions");
      const recordBtn = make("button", "zirc-btn-secondary zirc-shortcut-record", t("settings.shortcuts.record"));
      recordBtn.type = "button";
      recordBtn.setAttribute("aria-label", t("settings.shortcuts.record_aria", { action: label }));
      recordBtn.addEventListener("click", function () {
        startRecording(def.id, recordBtn);
      });
      if (def.rebindable === false) {
        recordBtn.disabled = true;
        recordBtn.title = t("settings.shortcuts.fixed");
      }
      const resetBtn = make("button", "zirc-btn-secondary zirc-shortcut-reset", t("settings.shortcuts.reset"));
      resetBtn.type = "button";
      resetBtn.setAttribute("aria-label", t("settings.shortcuts.reset_aria", { action: label }));
      resetBtn.addEventListener("click", function () {
        if (!currentOverride(def.id)) return;
        if (resetShortcutOverride(def.id)) renderContentPreservingFocus();
      });
      if (!currentOverride(def.id)) resetBtn.disabled = true;
      actionsCell.appendChild(recordBtn);
      actionsCell.appendChild(resetBtn);
      tr.appendChild(labelCell);
      tr.appendChild(keyCell);
      tr.appendChild(contextCell);
      tr.appendChild(actionsCell);
      tbody.appendChild(tr);
      if (conflictId) {
        const conflictRow = make("tr", "zirc-shortcut-conflict-row");
        const conflictCell = document.createElement("td");
        conflictCell.colSpan = 4;
        const conflictEl = make(
          "p",
          "zirc-shortcut-conflict",
          t("settings.shortcuts.conflict", { action: shortcutLabelForId(conflictId) })
        );
        conflictEl.setAttribute("role", "alert");
        conflictCell.appendChild(conflictEl);
        conflictRow.appendChild(conflictCell);
        tbody.appendChild(conflictRow);
      }
    }
    table.appendChild(tbody);
    panel.appendChild(table);
    const hint = make("p", "zirc-setting-hint", t("settings.shortcuts.hint"));
    panel.appendChild(hint);
  }

  function comboFromEvent(ev) {
    const api = shortcutsRegistry();
    if (api && typeof api.comboFromEvent === "function") return api.comboFromEvent(ev);
    const parts = [];
    if (ev.ctrlKey || ev.metaKey) parts.push("Ctrl");
    if (ev.altKey) parts.push("Alt");
    if (ev.shiftKey) parts.push("Shift");
    let key = typeof ev.key === "string" ? ev.key : "";
    if (["Control", "Meta", "Alt", "Shift", "OS", "CapsLock", "Dead", "Unidentified"].indexOf(key) >= 0) {
      return null;
    }
    if (!key) return null;
    if (key === " ") key = "Space";
    if (key === "Esc") key = "Escape";
    if (key === "Up") key = "ArrowUp";
    if (key === "Down") key = "ArrowDown";
    if (key === "Left") key = "ArrowLeft";
    if (key === "Right") key = "ArrowRight";
    if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && (key === "+" || key === "=")) {
      key = "+";
      const shiftIndex = parts.indexOf("Shift");
      if (shiftIndex >= 0) parts.splice(shiftIndex, 1);
    } else if (key.length === 1) {
      key = key.toUpperCase();
    }
    if (!key) return null;
    parts.push(key);
    return parts.join("+");
  }

  function shortcutErrorMessage(reason) {
    if (reason === "reserved") return t("settings.shortcuts.reserved");
    if (reason === "fixed") return t("settings.shortcuts.fixed");
    return t("settings.shortcuts.invalid");
  }

  function showRecordError(trigger, actionId, message) {
    announceSettings(message, true);
    const row = trigger && typeof trigger.closest === "function" ? trigger.closest("tr") : null;
    if (row) {
      const old = row.querySelector(".zirc-shortcut-conflict");
      if (old && old.parentNode) old.parentNode.removeChild(old);
      const conflictEl = make("p", "zirc-shortcut-conflict", message);
      conflictEl.id = "shortcut-conflict-" + actionId;
      conflictEl.setAttribute("role", "alert");
      const actionsCell = row.querySelector(".zirc-shortcuts-actions");
      if (actionsCell) actionsCell.appendChild(conflictEl);
      trigger.setAttribute("aria-describedby", conflictEl.id);
    }
    if (trigger && typeof trigger.focus === "function") trigger.focus();
  }

  function startRecording(actionId, trigger) {
    const entry = shortcutEntries().find((item) => item.id === actionId);
    if (entry && entry.rebindable === false) return;
    endRecording();
    state.recordingAction = { id: actionId, trigger: trigger };
    trigger.classList.add("is-recording");
    trigger.setAttribute("aria-pressed", "true");
    trigger.textContent = t("settings.shortcuts.record_prompt");
    announceSettings(
      t("settings.shortcuts.recording", { action: shortcutLabelForId(actionId) }),
      false
    );
    if (typeof trigger.focus === "function") trigger.focus();
    const listener = function (ev) {
      ev.preventDefault();
      ev.stopPropagation();
      if (ev.key === "Escape" && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
        endRecording();
        return;
      }
      const combo = comboFromEvent(ev);
      if (!combo) return;
      const api = shortcutsRegistry();
      let validation = { ok: true, combination: combo };
      if (api && typeof api.validateBinding === "function") {
        validation = api.validateBinding(combo, actionId);
      }
      if (!validation || validation.ok !== true) {
        endRecording();
        showRecordError(trigger, actionId, shortcutErrorMessage(validation && validation.reason));
        return;
      }
      const normalized = validation.combination;
      const conflictId = findShortcutConflict(actionId, normalized);
      if (conflictId) {
        endRecording();
        showRecordError(
          trigger,
          actionId,
          t("settings.shortcuts.conflict", { action: shortcutLabelForId(conflictId) })
        );
        return;
      }
      endRecording();
      const result = saveShortcutOverride(actionId, normalized);
      if (result && result.ok === false) {
        const message =
          result.reason === "conflict"
            ? t("settings.shortcuts.conflict", { action: shortcutLabelForId(result.conflict) })
            : shortcutErrorMessage(result.reason);
        showRecordError(trigger, actionId, message);
        return;
      }
      announceSettings(t("settings.shortcuts.recorded", { keys: normalized }), false);
      renderContentPreservingFocus();
    };
    state.recordingListener = listener;
    document.addEventListener("keydown", listener, true);
  }

  function endRecording() {
    if (state.recordingListener) {
      document.removeEventListener("keydown", state.recordingListener, true);
      state.recordingListener = null;
    }
    if (!state.recordingAction) return;
    const trigger = state.recordingAction.trigger;
    state.recordingAction = null;
    if (trigger) {
      trigger.classList.remove("is-recording");
      trigger.removeAttribute("aria-pressed");
      trigger.removeAttribute("aria-describedby");
      trigger.textContent = t("settings.shortcuts.record");
      if (typeof trigger.focus === "function") trigger.focus();
    }
  }

  function suspendRecording() {
    if (state.recordingListener) {
      document.removeEventListener("keydown", state.recordingListener, true);
      state.recordingListener = null;
    }
    if (!state.recordingAction) return;
    const trigger = state.recordingAction.trigger;
    state.recordingAction = null;
    if (trigger) {
      trigger.classList.remove("is-recording");
      trigger.removeAttribute("aria-pressed");
      trigger.removeAttribute("aria-describedby");
    }
  }

  function renderHistory(panel) {
    const view = state.view;
    appendToggle(panel, {
      id: "history-logging",
      label: function () {
        return t("settings.history.logging.label");
      },
      desc: function () {
        return t("settings.history.logging.desc");
      },
      value: view.history.logging,
      onChange: function (value) {
        view.history.logging = value;
        sendPatch({ history: { logging: value } });
      },
    });
    const retentionField = createNumberInput(
      "history-retention",
      view.history.retention_days,
      1,
      3650,
      function (value) {
        view.history.retention_days = value;
        schedulePatch("history.retention_days", { history: { retention_days: value } });
      }
    );
    const retentionRow = createRow(
      "history-retention",
      t("settings.history.retention.label"),
      t("settings.history.retention.desc"),
      retentionField.control,
      "history-retention"
    );
    retentionRow.label.setAttribute("for", "history-retention");
    linkControl(retentionField.control, retentionRow, "history-retention");
    const retentionError = attachErrorToRow(retentionRow);
    retentionField.bind(retentionError);
    panel.appendChild(retentionRow.row);

    renderPerNetworkOverrides(panel, view);

    appendSelect(panel, {
      id: "history-export-format",
      label: function () {
        return t("settings.history.export_format.label");
      },
      desc: function () {
        return t("settings.history.export_format.desc");
      },
      value: view.history.export_format,
      options: [
        option("txt", function () {
          return t("settings.export_format.txt");
        }),
        option("json", function () {
          return t("settings.export_format.json");
        }),
        option("markdown", function () {
          return t("settings.export_format.markdown");
        }),
      ],
      onChange: function (value) {
        view.history.export_format = value;
        sendPatch({ history: { export_format: value } });
      },
    });
    renderExportAction(panel, view);
    renderClearHistoryAction(panel);
    renderPathsInfo(panel, view);
    renderKeyringStatus(panel, view);
  }

  function renderPerNetworkOverrides(panel, view) {
    const rowInfo = createRow(
      "history-per-network",
      t("settings.history.per_network.label"),
      t("settings.history.per_network.desc"),
      null,
      null
    );
    const editor = make("div", "zirc-list-editor");
    editor.setAttribute("role", "group");
    editor.setAttribute("aria-labelledby", rowInfo.label.id);
    editor.setAttribute("aria-describedby", rowInfo.desc.id);
    const errorEl = make("p", "zirc-setting-error");
    errorEl.id = "history-per-network-error";
    errorEl.setAttribute("role", "alert");
    errorEl.hidden = true;
    rowInfo.row.firstChild.appendChild(errorEl);

    function renderOverrides() {
      const existing = Array.from(editor.querySelectorAll(".zirc-list-item"));
      for (const item of existing) editor.removeChild(item);
      const addRow = editor.querySelector(".zirc-list-add-row");
      const map = state.view.history.per_network || {};
      const keys = Object.keys(map);
      const servers = state.view.servers || [];
      for (const networkId of keys) {
        const override = map[networkId] || {};
        const itemRow = make("div", "zirc-list-item");
        const netSelect = make("select", "zirc-input zirc-select zirc-list-field");
        netSelect.setAttribute("aria-label", t("settings.history.per_network.network_aria"));
        const options = servers.slice();
        if (!options.some((s) => s.profile_id === networkId)) {
          options.push({ profile_id: networkId, name: networkId });
        }
        for (const server of options) {
          const opt = document.createElement("option");
          opt.value = server.profile_id;
          opt.textContent = server.name || server.profile_id;
          if (server.profile_id === networkId) opt.selected = true;
          netSelect.appendChild(opt);
        }
        netSelect.addEventListener("change", function () {
          const nextId = netSelect.value;
          if (nextId === networkId || map[nextId]) return;
          const nextMap = Object.assign({}, state.view.history.per_network);
          delete nextMap[networkId];
          nextMap[nextId] = override;
          state.view.history.per_network = nextMap;
          renderOverrides();
          sendPatchNow("history.per_network", { history: { per_network: nextMap } });
        });
        const logSelect = make("select", "zirc-input zirc-select zirc-list-field");
        logSelect.setAttribute("aria-label", t("settings.history.per_network.logging_aria"));
        const logOptions = [
          ["inherit", t("settings.history.per_network.inherit")],
          ["on", t("settings.history.per_network.on")],
          ["off", t("settings.history.per_network.off")],
        ];
        for (const pair of logOptions) {
          const opt = document.createElement("option");
          opt.value = pair[0];
          opt.textContent = pair[1];
          if (
            (pair[0] === "inherit" && override.logging === undefined) ||
            (pair[0] === "on" && override.logging === true) ||
            (pair[0] === "off" && override.logging === false)
          ) {
            opt.selected = true;
          }
          logSelect.appendChild(opt);
        }
        logSelect.addEventListener("change", function () {
          const nextMap = Object.assign({}, state.view.history.per_network);
          const nextOver = Object.assign({}, override);
          if (logSelect.value === "inherit") delete nextOver.logging;
          else nextOver.logging = logSelect.value === "on";
          if (nextOver.logging === undefined && nextOver.retention_days === undefined) {
            delete nextMap[networkId];
          } else {
            nextMap[networkId] = nextOver;
          }
          state.view.history.per_network = nextMap;
          sendPatchNow("history.per_network", { history: { per_network: nextMap } });
        });
        const retentionInput = make("input", "zirc-input zirc-list-field");
        retentionInput.type = "number";
        retentionInput.min = "1";
        retentionInput.max = "3650";
        retentionInput.step = "1";
        retentionInput.placeholder = t("settings.history.per_network.inherit");
        retentionInput.setAttribute("aria-label", t("settings.history.per_network.retention_aria"));
        if (typeof override.retention_days === "number") {
          retentionInput.value = String(override.retention_days);
        }
        retentionInput.addEventListener("input", function () {
          const raw = retentionInput.value.trim();
          const nextMap = Object.assign({}, state.view.history.per_network);
          const nextOver = Object.assign({}, override);
          if (!raw) {
            setControlInvalid(retentionInput, errorEl, "");
            delete nextOver.retention_days;
          } else {
            const parsed = Number(raw);
            if (!Number.isFinite(parsed) || !Number.isInteger(parsed) || parsed < 1 || parsed > 3650) {
              setControlInvalid(
                retentionInput,
                errorEl,
                t("settings.validation.range", { min: 1, max: 3650 })
              );
              return;
            }
            setControlInvalid(retentionInput, errorEl, "");
            nextOver.retention_days = parsed;
          }
          if (nextOver.logging === undefined && nextOver.retention_days === undefined) {
            delete nextMap[networkId];
          } else {
            nextMap[networkId] = nextOver;
          }
          state.view.history.per_network = nextMap;
          schedulePatch("history.per_network", { history: { per_network: nextMap } });
        });
        const removeBtn = make("button", "zirc-icon-btn zirc-list-remove", "×");
        removeBtn.type = "button";
        removeBtn.setAttribute("aria-label", t("settings.list.remove_aria", { value: networkId }));
        removeBtn.addEventListener("click", function () {
          const nextMap = Object.assign({}, state.view.history.per_network);
          delete nextMap[networkId];
          state.view.history.per_network = nextMap;
          renderOverrides();
          sendPatchNow("history.per_network", { history: { per_network: nextMap } });
        });
        itemRow.appendChild(netSelect);
        itemRow.appendChild(logSelect);
        itemRow.appendChild(retentionInput);
        itemRow.appendChild(removeBtn);
        editor.insertBefore(itemRow, addRow);
      }
    }

    const addRow = make("div", "zirc-list-add-row");
    const addBtn = make("button", "zirc-btn-secondary zirc-list-add", t("settings.history.per_network.add"));
    addBtn.type = "button";
    addBtn.disabled = (state.view.servers || []).length === 0;
    addBtn.addEventListener("click", function () {
      const map = Object.assign({}, state.view.history.per_network);
      const servers = state.view.servers || [];
      const candidate = servers.find((s) => !map[s.profile_id]);
      if (!candidate) {
        setControlInvalid(addBtn, errorEl, t("settings.history.per_network.all_added"));
        return;
      }
      map[candidate.profile_id] = {};
      state.view.history.per_network = map;
      setControlInvalid(addBtn, errorEl, "");
      renderOverrides();
      sendPatchNow("history.per_network", { history: { per_network: map } });
    });
    addRow.appendChild(addBtn);
    editor.appendChild(addRow);
    renderOverrides();
    rowInfo.controlWrap.appendChild(editor);
    panel.appendChild(rowInfo.row);
  }

  function renderExportAction(panel, view) {
    const rowInfo = createRow(
      "history-export-channel",
      t("settings.history.export.label"),
      t("settings.history.export.desc"),
      null,
      null
    );
    const btn = make("button", "zirc-btn-secondary", t("settings.history.export.button"));
    btn.type = "button";
    btn.addEventListener("click", function () {
      const commands = window.zircCommands;
      let format = view.history.export_format || "txt";
      if (format === "md") format = "markdown";
      if (commands && typeof commands.exportChannel === "function") {
        commands.exportChannel(null, null, format);
      } else {
        emit("export_channel", { format: format });
      }
      announceSettings(t("settings.history.export.triggered"));
    });
    rowInfo.controlWrap.appendChild(btn);
    linkControl(rowInfo.controlWrap, rowInfo, null);
    panel.appendChild(rowInfo.row);
  }

  function renderClearHistoryAction(panel) {
    const rowInfo = createRow(
      "history-clear",
      t("settings.history.clear.label"),
      t("settings.history.clear.desc"),
      null,
      null
    );
    const btn = make("button", "zirc-btn-secondary", t("settings.history.clear.button"));
    btn.type = "button";
    btn.addEventListener("click", function () {
      requestConfirm(t("settings.history.clear.confirm"), btn, function () {
        emit("clear_history");
        announceSettings(t("settings.history.clear.triggered"));
      });
    });
    rowInfo.controlWrap.appendChild(btn);
    linkControl(rowInfo.controlWrap, rowInfo, null);
    panel.appendChild(rowInfo.row);
  }

  function renderPathsInfo(panel, view) {
    const info = make("div", "zirc-settings-info");
    const title = make("h4", "zirc-settings-subtitle", t("settings.history.paths_title"));
    info.appendChild(title);
    const rows = [
      [t("settings.history.paths.config_dir"), view.paths.config_dir],
      [t("settings.history.paths.data_dir"), view.paths.data_dir],
      [t("settings.history.paths.logs_dir"), view.paths.logs_dir],
      [t("settings.history.paths.exports_dir"), view.paths.exports_dir],
    ];
    for (const pair of rows) {
      const row = make("div", "zirc-settings-info-row");
      const label = make("span", "zirc-settings-info-label", pair[0]);
      const value = make("code", "zirc-settings-info-value", pair[1] || "");
      row.appendChild(label);
      row.appendChild(value);
      info.appendChild(row);
    }
    panel.appendChild(info);
  }

  function renderKeyringStatus(panel, view) {
    const rowInfo = createRow(
      "history-keyring",
      t("settings.history.keyring.label"),
      t("settings.history.keyring.desc"),
      null,
      null
    );
    const status = make(
      "span",
      "zirc-settings-status",
      view.keyring_available
        ? t("settings.history.keyring.available")
        : t("settings.history.keyring.unavailable")
    );
    status.setAttribute("role", "status");
    rowInfo.controlWrap.appendChild(status);
    if (!view.keyring_available) {
      const warning = make("p", "zirc-setting-warning", t("settings.history.keyring.fallback_warning"));
      rowInfo.row.firstChild.appendChild(warning);
    }
    if (view.keyring_warnings.length > 0) {
      const list = make("ul", "zirc-settings-warnings");
      for (const warningText of view.keyring_warnings) {
        list.appendChild(make("li", "zirc-setting-warning", warningText));
      }
      rowInfo.row.firstChild.appendChild(list);
    }
    panel.appendChild(rowInfo.row);
  }

  function renderPrivacy(panel) {
    const view = state.view;
    const privacy = view.privacy;
    const proxyConfigured = Boolean(privacy.proxy);
    const proxyRow = appendToggle(panel, {
      id: "privacy-proxy",
      label: function () {
        return t("settings.privacy.proxy.label");
      },
      desc: function () {
        return t("settings.privacy.proxy.desc");
      },
      value: proxyConfigured,
      disabled: true,
      hint: function () {
        return t("settings.privacy.proxy.hint");
      },
      onChange: function () {},
    });
    proxyRow.toggle.setAttribute("aria-checked", proxyConfigured ? "true" : "false");

    appendSelect(panel, {
      id: "privacy-tls-policy",
      label: function () {
        return t("settings.privacy.tls_policy.label");
      },
      desc: function () {
        return t("settings.privacy.tls_policy.desc");
      },
      value: privacy.tls_policy,
      disabled: true,
      hint: function () {
        return t("settings.privacy.tls_policy.hint");
      },
      options: [
        option("verify", function () {
          return t("settings.privacy.tls_policy.verify");
        }),
        option("accept-self-signed", function () {
          return t("settings.privacy.tls_policy.accept_self_signed");
        }),
      ],
      onChange: function () {},
    });

    appendToggle(panel, {
      id: "privacy-previews",
      label: function () {
        return t("settings.privacy.previews.label");
      },
      desc: function () {
        return t("settings.privacy.previews.desc");
      },
      value: privacy.previews,
      warning: privacy.previews
        ? function () {
            return t("settings.privacy.previews.warning");
          }
        : null,
      warningClass: "zirc-privacy-warning",
      hint: privacy.previews
        ? function () {
            return t("settings.privacy.previews.hint");
          }
        : null,
      onChange: function (value) {
        view.privacy.previews = value;
        sendPatch({ privacy: { previews: value } });
        renderContentPreservingFocus();
      },
    });

    const typingEnabled = view.messages.caps.typing;
    appendToggle(panel, {
      id: "privacy-send-typing",
      label: function () {
        return t("settings.privacy.send_typing.label");
      },
      desc: function () {
        return t("settings.privacy.send_typing.desc");
      },
      value: privacy.send_typing,
      disabled: !typingEnabled,
      hint: typingEnabled
        ? function () {
            return t("settings.privacy.send_typing.hint");
          }
        : function () {
            return t("settings.privacy.send_typing.disabled_hint");
          },
      onChange: function (value) {
        view.privacy.send_typing = value;
        sendPatch({ privacy: { send_typing: value } });
      },
    });

    const sanitizeRow = createRow(
      "privacy-sanitize",
      t("settings.privacy.sanitize.label"),
      t("settings.privacy.sanitize.desc"),
      null,
      null
    );
    const sanitizeValue = make(
      "span",
      "zirc-settings-status",
      t("settings.privacy.sanitize.enabled")
    );
    sanitizeRow.controlWrap.appendChild(sanitizeValue);
    panel.appendChild(sanitizeRow.row);

    appendIgnoredListEditor(panel, "privacy-ignored");

    appendToggle(panel, {
      id: "privacy-use-keyring",
      label: function () {
        return t("settings.privacy.use_keyring.label");
      },
      desc: function () {
        return t("settings.privacy.use_keyring.desc");
      },
      value: privacy.use_keyring,
      warning:
        !view.keyring_available || view.keyring_warnings.length > 0
          ? function () {
              return t("settings.privacy.use_keyring.fallback_warning");
            }
          : null,
      onChange: function (value) {
        view.privacy.use_keyring = value;
        sendPatch({ privacy: { use_keyring: value } });
      },
    });
  }

  function renderAdvanced(panel) {
    const view = state.view;
    appendToggle(panel, {
      id: "advanced-raw-log",
      label: function () {
        return t("settings.advanced.raw_log.label");
      },
      desc: function () {
        return t("settings.advanced.raw_log.desc");
      },
      value: view.advanced.raw_log,
      hint: function () {
        return t("settings.advanced.raw_log.hint");
      },
      onChange: function (value) {
        view.advanced.raw_log = value;
        sendPatch({ advanced: { raw_log: value } });
        const rawLog = window.zircRawLog;
        if (rawLog && typeof rawLog.setEnabled === "function") {
          try {
            rawLog.setEnabled(value);
          } catch (_err) {
            // Panel state will be reconciled by the next settings snapshot.
          }
        }
      },
    });
    const rawLogRow = createRow(
      "advanced-raw-log-open",
      t("settings.advanced.raw_log.open_label"),
      t("settings.advanced.raw_log.open_desc"),
      null,
      null
    );
    const rawLogBtn = make(
      "button",
      "zirc-btn-secondary zirc-raw-log-open",
      t("settings.advanced.raw_log.open_button")
    );
    rawLogBtn.type = "button";
    rawLogBtn.addEventListener("click", function () {
      const api = window.zircRawLog;
      if (api && typeof api.open === "function") {
        try {
          api.open({ trigger: rawLogBtn });
        } catch (_err) {
          // Ignore panel open failures; settings stay usable.
        }
      }
    });
    rawLogRow.controlWrap.appendChild(rawLogBtn);
    panel.appendChild(rawLogRow.row);
    appendSelect(panel, {
      id: "advanced-log-level",
      label: function () {
        return t("settings.advanced.log_level.label");
      },
      desc: function () {
        return t("settings.advanced.log_level.desc");
      },
      value: view.advanced.log_level,
      options: [
        option("error", function () {
          return t("settings.log_level.error");
        }),
        option("warn", function () {
          return t("settings.log_level.warn");
        }),
        option("info", function () {
          return t("settings.log_level.info");
        }),
        option("debug", function () {
          return t("settings.log_level.debug");
        }),
      ],
      onChange: function (value) {
        view.advanced.log_level = value;
        sendPatch({ advanced: { log_level: value } });
      },
    });

    const exportRow = createRow(
      "advanced-export-config",
      t("settings.advanced.export_config.label"),
      t("settings.advanced.export_config.desc"),
      null,
      null
    );
    const exportBtn = make("button", "zirc-btn-secondary", t("settings.advanced.export_config.button"));
    exportBtn.type = "button";
    exportBtn.setAttribute("aria-describedby", "advanced-export-config-hint");
    exportBtn.addEventListener("click", function () {
      emit("export_config", { include_secrets: false });
    });
    exportRow.controlWrap.appendChild(exportBtn);
    const exportHint = make("p", "zirc-setting-hint", t("settings.advanced.export_config.hint"));
    exportHint.id = "advanced-export-config-hint";
    exportRow.row.firstChild.appendChild(exportHint);
    panel.appendChild(exportRow.row);

    const importRow = createRow(
      "advanced-import-config",
      t("settings.advanced.import_config.label"),
      t("settings.advanced.import_config.desc"),
      null,
      null
    );
    const importBtn = make("button", "zirc-btn-secondary", t("settings.advanced.import_config.button"));
    importBtn.type = "button";
    importBtn.setAttribute("aria-describedby", "advanced-import-config-hint");
    const importArea = make("textarea", "zirc-input");
    importArea.rows = 6;
    importArea.hidden = true;
    importArea.setAttribute("aria-label", t("settings.advanced.import_config.label"));
    const importApplyBtn = make("button", "zirc-btn-secondary", t("settings.advanced.import_config.button"));
    importApplyBtn.type = "button";
    importApplyBtn.hidden = true;
    importBtn.addEventListener("click", function () {
      const nextHidden = !importArea.hidden;
      importArea.hidden = nextHidden;
      importApplyBtn.hidden = nextHidden;
      if (!nextHidden) importArea.focus();
    });
    importApplyBtn.addEventListener("click", function () {
      const text = String(importArea.value || "");
      if (!text.trim()) return;
      requestConfirm(t("settings.advanced.import_config.desc"), importApplyBtn, function () {
        emit("import_config", { text: text });
      });
    });
    importRow.controlWrap.appendChild(importBtn);
    const importHint = make("p", "zirc-setting-hint", t("settings.advanced.import_config.hint"));
    importHint.id = "advanced-import-config-hint";
    importRow.row.firstChild.appendChild(importHint);
    importRow.row.firstChild.appendChild(importArea);
    importRow.row.firstChild.appendChild(importApplyBtn);
    panel.appendChild(importRow.row);

    const about = make("div", "zirc-settings-info");
    about.appendChild(make("h4", "zirc-settings-subtitle", t("settings.advanced.about_title")));
    const versionRow = make("div", "zirc-settings-info-row");
    versionRow.appendChild(make("span", "zirc-settings-info-label", t("settings.advanced.version_label")));
    versionRow.appendChild(make("code", "zirc-settings-info-value", "zirc 0.1.0"));
    about.appendChild(versionRow);
    const licenseRow = make("div", "zirc-settings-info-row");
    licenseRow.appendChild(make("span", "zirc-settings-info-label", t("settings.advanced.license_label")));
    licenseRow.appendChild(make("code", "zirc-settings-info-value", "GPL-3.0-or-later"));
    about.appendChild(licenseRow);
    panel.appendChild(about);

    const resetUiRow = createRow(
      "advanced-reset-ui",
      t("settings.advanced.reset_ui.label"),
      t("settings.advanced.reset_ui.desc"),
      null,
      null
    );
    const resetUiBtn = make("button", "zirc-btn-secondary", t("settings.advanced.reset_ui.button"));
    resetUiBtn.type = "button";
    resetUiBtn.addEventListener("click", function () {
      requestConfirm(t("settings.advanced.reset_ui.confirm"), resetUiBtn, function () {
        emit("reset_ui_state");
        announceSettings(t("settings.advanced.reset_ui.done"));
      });
    });
    resetUiRow.controlWrap.appendChild(resetUiBtn);
    panel.appendChild(resetUiRow.row);

    const resetAllRow = createRow(
      "advanced-reset-all",
      t("settings.advanced.reset_all.label"),
      t("settings.advanced.reset_all.desc"),
      null,
      null
    );
    const resetAllBtn = make("button", "zirc-btn-secondary", t("settings.advanced.reset_all.button"));
    resetAllBtn.type = "button";
    resetAllBtn.addEventListener("click", function () {
      requestConfirm(t("settings.advanced.reset_all.confirm"), resetAllBtn, function () {
        resetAllSettings();
      });
    });
    resetAllRow.controlWrap.appendChild(resetAllBtn);
    panel.appendChild(resetAllRow.row);
  }

  // ---------------------------------------------------------------------------
  // Search
  // ---------------------------------------------------------------------------

  function normalizeSearch(value) {
    const map = {
      ą: "a",
      ć: "c",
      ę: "e",
      ł: "l",
      ń: "n",
      ó: "o",
      ś: "s",
      ź: "z",
      ż: "z",
      ä: "a",
      ö: "o",
      ü: "u",
      ß: "s",
    };
    const lower = String(value || "").toLowerCase();
    let out = "";
    for (const ch of lower) {
      out += Object.prototype.hasOwnProperty.call(map, ch) ? map[ch] : ch;
    }
    return out;
  }

  function appendHighlighted(node, text, tokens) {
    const raw = String(text || "");
    if (!tokens || tokens.length === 0) {
      node.appendChild(document.createTextNode(raw));
      return;
    }
    const normalized = normalizeSearch(raw);
    const ranges = [];
    for (const token of tokens) {
      if (!token) continue;
      let from = 0;
      while (from < normalized.length) {
        const idx = normalized.indexOf(token, from);
        if (idx < 0) break;
        ranges.push([idx, idx + token.length]);
        from = idx + Math.max(1, token.length);
      }
    }
    if (ranges.length === 0) {
      node.appendChild(document.createTextNode(raw));
      return;
    }
    ranges.sort(function (a, b) {
      return a[0] - b[0] || a[1] - b[1];
    });
    const merged = [];
    for (const range of ranges) {
      const last = merged[merged.length - 1];
      if (last && range[0] <= last[1]) {
        last[1] = Math.max(last[1], range[1]);
      } else {
        merged.push([range[0], range[1]]);
      }
    }
    let cursor = 0;
    for (const range of merged) {
      const start = Math.max(0, Math.min(raw.length, range[0]));
      const end = Math.max(start, Math.min(raw.length, range[1]));
      if (start > cursor) node.appendChild(document.createTextNode(raw.slice(cursor, start)));
      if (end > start) {
        const mark = make("mark", "zirc-search-mark", raw.slice(start, end));
        node.appendChild(mark);
      }
      cursor = end;
    }
    if (cursor < raw.length) node.appendChild(document.createTextNode(raw.slice(cursor)));
  }

  function countSearchMatches(query) {
    const normalizedQuery = normalizeSearch(query).trim();
    if (!normalizedQuery) return 0;
    const tokens = normalizedQuery.split(/\s+/).filter(Boolean);
    if (tokens.length === 0) return 0;
    let count = 0;
    for (const entry of state.searchIndex) {
      const haystack = normalizeSearch(
        sectionLabel(entry.section) + " " + entry.label() + " " + entry.desc()
      );
      if (tokens.every((token) => haystack.indexOf(token) >= 0)) count += 1;
    }
    return count;
  }

  function renderSearchResults(panel) {
    const normalizedQuery = normalizeSearch(state.query).trim();
    const tokens = normalizedQuery.split(/\s+/).filter(Boolean);
    const matches = [];
    if (tokens.length > 0) {
      for (const entry of state.searchIndex) {
        const haystack = normalizeSearch(
          sectionLabel(entry.section) + " " + entry.label() + " " + entry.desc()
        );
        if (tokens.every((token) => haystack.indexOf(token) >= 0)) {
          matches.push(entry);
        }
      }
    }
    state.lastResultCount = matches.length;
    updateSearchStatus(matches.length);
    const title = make("h3", "zirc-settings-section-title", t("settings.search.title"));
    panel.appendChild(title);
    if (matches.length === 0) {
      panel.appendChild(make("p", "zirc-settings-empty", t("settings.search.empty")));
      return;
    }
    const list = make("div", "zirc-settings-search-results");
    list.setAttribute("role", "list");
    for (const entry of matches) {
      const btn = make("button", "zirc-settings-search-result");
      btn.type = "button";
      btn.setAttribute("role", "listitem");
      const section = make("span", "zirc-settings-search-section", sectionLabel(entry.section));
      const label = make("span", "zirc-settings-search-result-title");
      appendHighlighted(label, entry.label(), tokens);
      const desc = make("span", "zirc-settings-search-result-meta");
      appendHighlighted(desc, entry.desc(), tokens);
      btn.appendChild(section);
      btn.appendChild(label);
      btn.appendChild(desc);
      btn.addEventListener("click", function () {
        state.query = "";
        if (state.dom && state.dom.searchInput) state.dom.searchInput.value = "";
        selectSection(entry.section, true);
        focusSettingRow(entry.id);
      });
      list.appendChild(btn);
    }
    panel.appendChild(list);
  }

  function updateSearchStatus(count) {
    const el = state.dom && state.dom.searchStatus;
    if (!el) return;
    if (!state.query) {
      el.textContent = "";
      return;
    }
    el.textContent = t("settings.search.results", { count: count });
  }

  function focusSettingRow(id) {
    if (!state.dom || !state.dom.panel) return;
    const row = state.dom.panel.querySelector('[data-setting-id="' + id + '"]');
    if (!row) return;
    const focusable = row.querySelector(
      'button, input, select, textarea, [tabindex]:not([tabindex="-1"])'
    );
    if (focusable && typeof focusable.focus === "function") {
      focusable.focus();
      return;
    }
    if (typeof row.scrollIntoView === "function") {
      try {
        row.scrollIntoView({ block: "nearest" });
      } catch (_err) {
        // Best-effort scrolling in older WebViews.
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Reset / confirmation / announcements
  // ---------------------------------------------------------------------------

  function announceSettings(message, isError) {
    const live = state.dom && state.dom.live;
    if (!live) return;
    live.textContent = "";
    live.textContent = message;
    if (isError) live.setAttribute("data-error", "true");
    else live.removeAttribute("data-error");
  }

  function requestConfirm(message, trigger, onConfirm) {
    cancelConfirm();
    if (!state.dom || !state.dom.panel) return;
    const bar = make("div", "zirc-settings-confirm");
    bar.setAttribute("role", "alertdialog");
    bar.setAttribute("aria-modal", "false");
    const text = make("p", "zirc-settings-confirm-text", message);
    bar.appendChild(text);
    const confirmBtn = make("button", "zirc-btn-primary", t("settings.confirm"));
    confirmBtn.type = "button";
    const cancelBtn = make("button", "zirc-btn-secondary", t("settings.cancel"));
    cancelBtn.type = "button";
    confirmBtn.addEventListener("click", function () {
      removeConfirm();
      onConfirm();
    });
    cancelBtn.addEventListener("click", function () {
      cancelConfirm();
    });
    bar.appendChild(confirmBtn);
    bar.appendChild(cancelBtn);
    state.dom.panel.insertBefore(bar, state.dom.panel.firstChild);
    state.confirm = { el: bar, trigger: trigger };
    confirmBtn.focus();
  }

  function removeConfirm() {
    if (!state.confirm) return;
    const bar = state.confirm.el;
    if (bar && bar.parentNode) bar.parentNode.removeChild(bar);
    state.confirm = null;
  }

  function cancelConfirm() {
    if (!state.confirm) return;
    const trigger = state.confirm.trigger;
    removeConfirm();
    if (trigger && typeof trigger.focus === "function" && document.contains(trigger)) {
      trigger.focus();
    }
  }

  function requestResetSection(section, trigger) {
    requestConfirm(t("settings.reset_section_confirm", { section: sectionLabel(section) }), trigger, function () {
      resetSection(section);
    });
  }

  function sectionResetPatch(section) {
    const base = defaultView();
    switch (section) {
      case "general":
        return { general: clone(base.general) };
      case "appearance":
        return { appearance: clone(base.appearance) };
      case "messages":
        return { messages: clone(base.messages) };
      case "notifications":
        return { notifications: clone(base.notifications) };
      case "shortcuts":
        return { shortcuts: { overrides: {} } };
      case "history":
        return {
          history: {
            logging: base.history.logging,
            retention_days: base.history.retention_days,
            per_network: {},
            export_format: base.history.export_format,
          },
        };
      case "privacy":
        return {
          privacy: {
            proxy_enabled: false,
            proxy_kind: "socks5",
            proxy_host: "",
            proxy_port: 1080,
            tls_policy: base.privacy.tls_policy,
            previews: base.privacy.previews,
            send_typing: base.privacy.send_typing,
            sanitize: base.privacy.sanitize,
            use_keyring: base.privacy.use_keyring,
          },
        };
      case "advanced":
        return { advanced: clone(base.advanced) };
      default:
        return {};
    }
  }

  function applyResetToView(section) {
    const base = defaultView();
    if (section === "general") state.view.general = clone(base.general);
    else if (section === "appearance") state.view.appearance = clone(base.appearance);
    else if (section === "messages") state.view.messages = clone(base.messages);
    else if (section === "notifications") state.view.notifications = clone(base.notifications);
    else if (section === "shortcuts") state.view.shortcuts = { overrides: {} };
    else if (section === "history") {
      state.view.history = clone(base.history);
    } else if (section === "privacy") {
      state.view.privacy = clone(base.privacy);
    } else if (section === "advanced") {
      state.view.advanced = clone(base.advanced);
    }
  }

  function resetSection(section) {
    cancelAllScheduled();
    const patch = sectionResetPatch(section);
    applyResetToView(section);
    applySessionAppearance(state.view);
    applySessionMessages(state.view);
    sendPatch(patch);
    renderContentPreservingFocus();
    announceSettings(t("settings.reset_done", { section: sectionLabel(section) }));
  }

  function resetAllSettings() {
    cancelAllScheduled();
    const base = defaultView();
    const patch = {
      general: clone(base.general),
      appearance: clone(base.appearance),
      messages: clone(base.messages),
      notifications: clone(base.notifications),
      shortcuts: { overrides: {} },
      history: {
        logging: base.history.logging,
        retention_days: base.history.retention_days,
        per_network: {},
        export_format: base.history.export_format,
      },
      privacy: {
        proxy_enabled: false,
        proxy_kind: "socks5",
        proxy_host: "",
        proxy_port: 1080,
        tls_policy: base.privacy.tls_policy,
        previews: base.privacy.previews,
        send_typing: base.privacy.send_typing,
        sanitize: base.privacy.sanitize,
        use_keyring: base.privacy.use_keyring,
      },
      advanced: clone(base.advanced),
    };
    const servers = state.view.servers;
    state.view = normalizeView(
      Object.assign(clone(base), {
        servers: servers,
        paths: clone(state.view.paths),
        keyring_available: state.view.keyring_available,
        keyring_warnings: clone(state.view.keyring_warnings),
      })
    );
    applySessionAppearance(state.view);
    applySessionMessages(state.view);
    sendPatch(patch);
    renderContentPreservingFocus();
    announceSettings(t("settings.reset_all_done"));
  }

  // ---------------------------------------------------------------------------
  // View rendering and DOM shell
  // ---------------------------------------------------------------------------

  function renderSectionContent(panel, section) {
    renderSectionHeader(panel, section);
    switch (section) {
      case "general":
        renderGeneral(panel);
        break;
      case "appearance":
        renderAppearance(panel);
        break;
      case "messages":
        renderMessages(panel);
        break;
      case "notifications":
        renderNotifications(panel);
        break;
      case "shortcuts":
        renderShortcuts(panel);
        break;
      case "history":
        renderHistory(panel);
        break;
      case "privacy":
        renderPrivacy(panel);
        break;
      case "advanced":
        renderAdvanced(panel);
        break;
      default:
        renderGeneral(panel);
        break;
    }
  }

  function renderContent() {
    if (!state.dom || !state.dom.panel) return;
    const panel = state.dom.panel;
    clearChildren(panel);
    if (state.query) {
      renderSearchResults(panel);
    } else {
      updateSearchStatus(0);
      renderSectionContent(panel, state.activeSection);
    }
    updateNavState();
  }

  function renderContentPreservingFocus() {
    if (!state.dom || !state.dom.panel) return;
    const active = document.activeElement;
    let focusId = null;
    let focusRole = null;
    if (active && typeof active.closest === "function") {
      const row = active.closest("[data-setting-id]");
      if (row) focusId = row.getAttribute("data-setting-id");
      if (active.classList && active.classList.contains("zirc-settings-reset")) {
        focusRole = "reset";
      }
    }
    renderContent();
    if (focusId) {
      if (focusRole === "reset") {
        const row = state.dom.panel.querySelector('[data-setting-id="' + focusId + '"]');
        if (row) {
          const reset = row.querySelector(".zirc-settings-reset");
          if (reset) {
            reset.focus();
            return;
          }
        }
      }
      focusSettingRow(focusId);
    }
  }

  function updateNavState() {
    if (!state.dom) return;
    const items = state.dom.nav.querySelectorAll(".zirc-settings-nav-item");
    for (const item of items) {
      const section = item.getAttribute("data-section");
      const selected = !state.query && section === state.activeSection;
      item.setAttribute("aria-selected", selected ? "true" : "false");
      item.setAttribute("tabindex", selected ? "0" : "-1");
    }
    if (state.dom.panel) {
      state.dom.panel.setAttribute(
        "aria-labelledby",
        "settings-tab-" + (state.query ? state.activeSection : state.activeSection)
      );
    }
  }

  function selectSection(section, focusPanel) {
    if (SECTION_IDS.indexOf(section) < 0) section = "general";
    state.activeSection = section;
    state.query = "";
    if (state.dom && state.dom.searchInput) state.dom.searchInput.value = "";
    updateSearchStatus(0);
    renderContent();
    const navItem = state.dom && state.dom.nav.querySelector('[data-section="' + section + '"]');
    if (navItem && typeof navItem.focus === "function") navItem.focus();
    if (focusPanel && state.dom && state.dom.panel) {
      const heading = state.dom.panel.querySelector(".zirc-settings-section-title");
      if (heading) {
        if (!heading.hasAttribute("tabindex")) heading.setAttribute("tabindex", "-1");
        heading.focus();
      }
    }
    const scroller = state.dom && state.dom.panel;
    if (scroller) scroller.scrollTop = 0;
  }

  function ensureDom() {
    if (state.dom) return state.dom;
    const container = document.getElementById("settings-view");
    if (!container) return null;
    clearChildren(container);
    container.hidden = true;

    const shell = make("div", "zirc-settings");
    shell.setAttribute("role", "dialog");
    shell.setAttribute("aria-modal", "true");
    shell.setAttribute("aria-labelledby", "settings-title");

    const header = make("header", "zirc-settings-header");
    const title = make("h2", "zirc-settings-title", t("settings.title"));
    title.id = "settings-title";
    header.appendChild(title);

    const searchWrap = make("div", "zirc-settings-search-wrap");
    const searchLabel = make("label", "sr-only", t("settings.search_label"));
    searchLabel.setAttribute("for", "settings-search");
    const searchInput = make("input", "zirc-input zirc-settings-search");
    searchInput.type = "search";
    searchInput.id = "settings-search";
    searchInput.placeholder = t("settings.search_placeholder");
    searchInput.autocomplete = "off";
    searchInput.spellcheck = false;
    searchInput.setAttribute("aria-label", t("settings.search_label"));
    searchWrap.appendChild(searchLabel);
    searchWrap.appendChild(searchInput);
    header.appendChild(searchWrap);

    const closeBtn = make("button", "zirc-icon-btn zirc-settings-close", "×");
    closeBtn.type = "button";
    closeBtn.setAttribute("aria-label", t("settings.close"));
    closeBtn.title = t("settings.close");
    closeBtn.addEventListener("click", function () {
      close();
    });
    header.appendChild(closeBtn);
    shell.appendChild(header);

    const statusStrip = make("div", "zirc-settings-status-strip");
    const searchStatus = make("p", "zirc-settings-search-status", "");
    searchStatus.id = "settings-search-status";
    searchStatus.setAttribute("role", "status");
    searchStatus.setAttribute("aria-live", "polite");
    const live = make("p", "zirc-settings-live", "");
    live.id = "settings-live";
    live.setAttribute("role", "status");
    live.setAttribute("aria-live", "polite");
    statusStrip.appendChild(searchStatus);
    statusStrip.appendChild(live);
    shell.appendChild(statusStrip);

    const layout = make("div", "zirc-settings-layout");
    const nav = make("nav", "zirc-settings-nav");
    nav.setAttribute("role", "tablist");
    nav.setAttribute("aria-orientation", "vertical");
    nav.setAttribute("aria-label", t("settings.categories_aria"));
    for (const section of SECTION_IDS) {
      const item = make("button", "zirc-settings-nav-item", sectionLabel(section));
      item.type = "button";
      item.setAttribute("role", "tab");
      item.id = "settings-tab-" + section;
      item.setAttribute("data-section", section);
      item.setAttribute("aria-controls", "settings-panel");
      item.setAttribute("aria-selected", "false");
      item.setAttribute("tabindex", "-1");
      item.addEventListener("click", function () {
        selectSection(section, false);
      });
      nav.appendChild(item);
    }
    layout.appendChild(nav);

    const panel = make("div", "zirc-settings-content");
    panel.id = "settings-panel";
    panel.setAttribute("role", "tabpanel");
    panel.setAttribute("tabindex", "0");
    layout.appendChild(panel);
    shell.appendChild(layout);

    container.appendChild(shell);
    state.dom = {
      container: container,
      shell: shell,
      title: title,
      searchInput: searchInput,
      searchStatus: searchStatus,
      live: live,
      nav: nav,
      panel: panel,
      closeBtn: closeBtn,
    };
    state.searchIndex = buildSearchIndex();

    searchInput.addEventListener("input", function () {
      state.query = searchInput.value.trim();
      renderContent();
    });
    searchInput.addEventListener("keydown", function (ev) {
      if (ev.key === "Escape" && state.query) {
        ev.preventDefault();
        ev.stopPropagation();
        state.query = "";
        searchInput.value = "";
        renderContent();
      }
    });
    nav.addEventListener("keydown", handleNavKeydown);
    return state.dom;
  }

  function handleNavKeydown(ev) {
    if (!state.dom) return;
    const items = Array.from(state.dom.nav.querySelectorAll(".zirc-settings-nav-item"));
    if (items.length === 0) return;
    const currentIndex = items.indexOf(document.activeElement);
    if (ev.key === "ArrowDown" || ev.key === "ArrowUp" || ev.key === "Home" || ev.key === "End") {
      ev.preventDefault();
      let nextIndex = currentIndex;
      if (ev.key === "Home") nextIndex = 0;
      else if (ev.key === "End") nextIndex = items.length - 1;
      else if (ev.key === "ArrowDown") nextIndex = currentIndex < 0 ? 0 : (currentIndex + 1) % items.length;
      else nextIndex = currentIndex <= 0 ? items.length - 1 : currentIndex - 1;
      for (const item of items) item.setAttribute("tabindex", "-1");
      items[nextIndex].setAttribute("tabindex", "0");
      items[nextIndex].focus();
      return;
    }
    if (ev.key === "Enter" || ev.key === " ") {
      if (currentIndex >= 0) {
        ev.preventDefault();
        selectSection(items[currentIndex].getAttribute("data-section"), false);
      }
    }
  }

  function rerenderLabels() {
    if (!state.dom) return;
    state.dom.title.textContent = t("settings.title");
    state.dom.shell.setAttribute("aria-labelledby", "settings-title");
    state.dom.closeBtn.setAttribute("aria-label", t("settings.close"));
    state.dom.closeBtn.title = t("settings.close");
    state.dom.searchInput.placeholder = t("settings.search_placeholder");
    state.dom.searchInput.setAttribute("aria-label", t("settings.search_label"));
    state.dom.nav.setAttribute("aria-label", t("settings.categories_aria"));
    const items = state.dom.nav.querySelectorAll(".zirc-settings-nav-item");
    for (const item of items) {
      item.textContent = sectionLabel(item.getAttribute("data-section"));
    }
    const active = document.activeElement;
    let focusId = null;
    if (active && typeof active.closest === "function") {
      const row = active.closest("[data-setting-id]");
      if (row) focusId = row.getAttribute("data-setting-id");
    }
    renderContent();
    if (focusId) focusSettingRow(focusId);
    updateSearchStatus(state.lastResultCount);
  }

  function getFocusable(container) {
    if (!container) return [];
    const nodes = Array.prototype.slice.call(
      container.querySelectorAll(
        'button, input, select, textarea, a[href], [tabindex]:not([tabindex="-1"])'
      )
    );
    return nodes.filter(function (node) {
      if (node.disabled) return false;
      if (node.hidden) return false;
      if (node.getAttribute && node.getAttribute("aria-hidden") === "true") return false;
      return true;
    });
  }

  function hasHigherModalOpen() {
    try {
      const rawLog = window.zircRawLog;
      if (rawLog && typeof rawLog.isOpen === "function" && rawLog.isOpen()) {
        return true;
      }
      if (typeof document.querySelector === "function") {
        return Boolean(
          document.querySelector(
            ".zirc-modal-backdrop:not([hidden]), .zirc-quick-switcher"
          )
        );
      }
    } catch (_err) {
      // Treat lookup failures as no higher overlay.
    }
    return false;
  }

  function handleDocumentFocusIn(ev) {
    if (!state.isOpen || hasHigherModalOpen()) return;
    const shell = state.dom && state.dom.shell;
    if (!shell) return;
    const target = ev ? ev.target : null;
    if (target && (target === shell || shell.contains(target))) return;
    const focusables = getFocusable(shell);
    if (focusables.length > 0) focusables[0].focus();
    else if (typeof shell.focus === "function") {
      shell.setAttribute("tabindex", "-1");
      shell.focus();
    }
  }

  function handleDocumentKeydown(ev) {
    if (!state.isOpen) return;
    if (state.recordingAction) return;
    if (hasHigherModalOpen()) return;
    if (ev.key === "Escape") {
      const active = document.activeElement;
      if (state.dom && active === state.dom.searchInput && state.query) {
        ev.preventDefault();
        ev.stopPropagation();
        state.query = "";
        state.dom.searchInput.value = "";
        renderContent();
        return;
      }
      if (state.confirm) {
        ev.preventDefault();
        ev.stopPropagation();
        cancelConfirm();
        return;
      }
      ev.preventDefault();
      ev.stopPropagation();
      close();
      return;
    }
    if (ev.key === "Tab") {
      const shell = state.dom && state.dom.shell;
      const focusables = getFocusable(shell);
      if (focusables.length === 0) return;
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      if (ev.shiftKey) {
        if (document.activeElement === first || !shell.contains(document.activeElement)) {
          ev.preventDefault();
          last.focus();
        }
      } else if (document.activeElement === last || !shell.contains(document.activeElement)) {
        ev.preventDefault();
        first.focus();
      }
      return;
    }
    if ((ev.ctrlKey || ev.metaKey) && ev.key === ",") {
      ev.preventDefault();
    }
  }

  function open(section) {
    const dom = ensureDom();
    if (!dom) return false;
    endRecording();
    cancelConfirm();
    if (!state.isOpen) {
      state.trigger = document.activeElement;
    }
    state.isOpen = true;
    if (typeof section === "string" && SECTION_IDS.indexOf(section) >= 0) {
      state.activeSection = section;
    } else if (!state.activeSection) {
      state.activeSection = "general";
    }
    state.query = "";
    dom.searchInput.value = "";
    dom.container.hidden = false;
    renderContent();
    document.addEventListener("keydown", handleDocumentKeydown, true);
    document.addEventListener("focusin", handleDocumentFocusIn, true);
    const activeTab = dom.nav.querySelector('[data-section="' + state.activeSection + '"]');
    if (activeTab) activeTab.focus();
    else dom.searchInput.focus();
    return true;
  }

  function close() {
    if (!state.isOpen) return false;
    endRecording();
    cancelConfirm();
    flushPendingPatches();
    state.isOpen = false;
    document.removeEventListener("keydown", handleDocumentKeydown, true);
    document.removeEventListener("focusin", handleDocumentFocusIn, true);
    if (state.dom && state.dom.container) state.dom.container.hidden = true;
    const trigger = state.trigger;
    state.trigger = null;
    const settingsButton = document.getElementById("btn-open-settings");
    const target =
      trigger &&
      trigger !== document.body &&
      typeof trigger.focus === "function" &&
      document.contains(trigger)
        ? trigger
        : settingsButton && typeof settingsButton.focus === "function"
          ? settingsButton
          : null;
    if (target && typeof target.focus === "function") target.focus();
    return true;
  }

  function isOpen() {
    return state.isOpen;
  }

  function search(query) {
    const text = typeof query === "string" ? query : "";
    if (!state.isOpen) {
      state.query = text;
      return countSearchMatches(text);
    }
    const dom = ensureDom();
    if (dom) dom.searchInput.value = text;
    state.query = text.trim();
    renderContent();
    return state.lastResultCount;
  }

  function applyOverridesToRegistry(rawOverrides) {
    const api = shortcutsRegistry();
    if (!api || typeof api.applyOverrides !== "function") return rawOverrides;
    try {
      const applied = api.applyOverrides(rawOverrides);
      return applied && typeof applied === "object" ? applied : {};
    } catch (_err) {
      return rawOverrides;
    }
  }

  function setSnapshot(raw) {
    const normalized = normalizeView(raw);
    normalized.shortcuts.overrides = applyOverridesToRegistry(normalized.shortcuts.overrides);
    state.confirmed = clone(normalized);
    state.view = normalized;
    if (state.isOpen) rerenderLabels();
  }

  function revert() {
    cancelAllScheduled();
    const restored = clone(state.confirmed);
    restored.shortcuts.overrides = applyOverridesToRegistry(restored.shortcuts.overrides);
    state.view = restored;
    if (state.isOpen) rerenderLabels();
  }

  function setSelfNicks(nicks) {
    state.selfNicks = [];
    if (!Array.isArray(nicks)) return;
    for (const nick of nicks) {
      if (typeof nick !== "string") continue;
      const trimmed = nick.trim();
      if (trimmed && state.selfNicks.indexOf(trimmed) < 0) state.selfNicks.push(trimmed);
    }
  }

  function getSnapshot() {
    return clone(state.view);
  }

  document.addEventListener("zirc:locale-changed", function () {
    if (!state.isOpen) return;
    const recordingId = state.recordingAction ? state.recordingAction.id : null;
    if (recordingId) suspendRecording();
    rerenderLabels();
    if (recordingId && state.dom && state.dom.panel) {
      const row = state.dom.panel.querySelector('[data-setting-id="shortcut-' + recordingId + '"]');
      const btn = row ? row.querySelector(".zirc-shortcut-record") : null;
      if (btn && !btn.disabled) startRecording(recordingId, btn);
    }
  });

  window.zircSettings = Object.freeze({
    open: open,
    close: close,
    isOpen: isOpen,
    search: search,
    setSnapshot: setSnapshot,
    revert: revert,
    getSnapshot: getSnapshot,
    setSelfNicks: setSelfNicks,
  });
})();
