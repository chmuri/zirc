/**
 * zirc — Windowed, accessible, XSS-safe DOM chat renderer.
 *
 * Security contract:
 * - Never injects raw HTML strings or dynamically evaluates code.
 * - All IRC text is inserted strictly via document.createTextNode().
 * - External links never navigate the WebView; they invoke the native IPC bridge.
 * - DOM window is capped at MAX_DOM_MESSAGES (default 300) with scroll anchoring.
 */
(function () {
  "use strict";

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }

  const DEFAULT_MAX_DOM_MESSAGES = 300;
  const AUTOSCROLL_THRESHOLD_PX = 48;
  const ARIA_LIVE_DEBOUNCE_MS = 400;
  // Legacy fallback only; the engine (irc-core::coalesce) decides coalescing.
  const FALLBACK_COALESCE_WINDOW_MS = 5 * 60 * 1000;
  const MS_PER_DAY = 86_400 * 1000;
  const SENDER_PREFIXES = ["~", "&", "@", "%", "+"];
  const SYSTEM_GROUP_WINDOW_MS = 10 * 1000;
  const SMART_HIDE_WINDOW_MS = 5 * 60 * 1000;
  const SYSTEM_EVENT_TYPES = ["join", "part", "quit", "nick", "mode", "topic", "kick"];
  const DEFAULT_SYSTEM_EVENTS_MODE = "smart-hide";
  const HISTORY_SCROLL_THRESHOLD_PX = 80;
  const HISTORY_PAGE_LIMIT = 50;
  const MAX_HISTORY_LIMIT = 100;
  const PENDING_DISPLAY_CAP = 99;
  const PENDING_INTERNAL_CAP = 999;
  function normalizeDelivery(value) {
    if (typeof value !== "string") return "";
    const normalized = value.trim().toLowerCase();
    return normalized === "pending" ||
      normalized === "sent" ||
      normalized === "failed"
      ? normalized
      : "";
  }

  function messageOriginalText(msg) {
    if (!msg || typeof msg !== "object") return "";
    if (typeof msg.plainText === "string" && msg.plainText.length > 0) {
      return msg.plainText;
    }
    if (typeof msg.text === "string" && msg.text.length > 0) {
      return msg.text;
    }
    if (Array.isArray(msg.spans)) {
      return msg.spans
        .map((span) => (span && typeof span.text === "string" ? span.text : ""))
        .join("");
    }
    return "";
  }

  function normalizeSystemEvent(msg) {
    if (!msg || typeof msg !== "object") return "";
    const raw =
      typeof msg.systemEvent === "string"
        ? msg.systemEvent
        : typeof msg.system_event === "string"
          ? msg.system_event
          : "";
    const normalized = raw.trim().toLowerCase();
    return SYSTEM_EVENT_TYPES.indexOf(normalized) >= 0 ? normalized : "";
  }

  function normalizeSystemEventsMode(value) {
    if (typeof value !== "string") return null;
    const normalized = value.trim().toLowerCase();
    if (normalized === "show-all" || normalized === "all") return "show-all";
    if (normalized === "smart-hide" || normalized === "smart") return "smart-hide";
    if (normalized === "hide-all" || normalized === "hidden") return "hide-all";
    return null;
  }

  function systemEventIconName(event) {
    switch (event) {
      case "join":
        return "users";
      case "part":
      case "quit":
        return "leave";
      case "nick":
        return "edit";
      case "mode":
        return "settings";
      case "topic":
        return "thread";
      case "kick":
        return "warning";
      default:
        return "info";
    }
  }

  function createSystemEventIcon(event) {
    const holder = document.createElement("span");
    holder.className = "zirc-system-icon";
    holder.setAttribute("aria-hidden", "true");
    const icons = window.zircIcons;
    if (icons && typeof icons.icon === "function") {
      try {
        holder.appendChild(icons.icon(systemEventIconName(event), 16));
      } catch (_err) {
        // Icon rendering must never break message rendering.
      }
    }
    return holder;
  }

  function systemEventDetail(msg) {
    if (!msg || typeof msg !== "object") return "";
    if (typeof msg.systemDetail === "string") return msg.systemDetail;
    if (typeof msg.system_detail === "string") return msg.system_detail;
    return "";
  }

  function parsePingTimeoutSeconds(reason) {
    if (typeof reason !== "string" || reason.length > 128) return null;
    const match = /^ping timeout:\s*(\d+)\s*seconds?$/i.exec(reason.trim());
    if (!match) return null;
    const seconds = Number(match[1]);
    return Number.isSafeInteger(seconds) && seconds > 0 ? seconds : null;
  }

  function createQuitEventContent(msg) {
    const content = document.createElement("div");
    content.className = "zirc-system-event-content";

    const main = document.createElement("div");
    main.className = "zirc-system-event-main";

    const nick = document.createElement("span");
    nick.className = "zirc-system-event-nick";
    nick.setAttribute("dir", "auto");
    nick.textContent = String(msg && msg.author ? msg.author : "");
    main.appendChild(nick);

    const separator = document.createElement("span");
    separator.className = "zirc-system-event-separator";
    separator.setAttribute("aria-hidden", "true");
    separator.textContent = "—";
    main.appendChild(separator);

    const description = document.createElement("span");
    description.className = "zirc-system-event-description";
    description.textContent = t("chat.system.quit");
    main.appendChild(description);

    const reason = systemEventDetail(msg).trim();
    const timeoutSeconds = parsePingTimeoutSeconds(reason);
    if (timeoutSeconds !== null) {
      content.classList.add("is-timeout");
      const context = document.createElement("span");
      context.className = "zirc-system-event-context";
      context.textContent = t("chat.system.ping_timeout", {
        seconds: String(timeoutSeconds),
      });
      main.appendChild(context);
    }
    content.appendChild(main);

    if (reason) {
      const details = document.createElement("details");
      details.className = "zirc-system-event-details";
      const summary = document.createElement("summary");
      summary.textContent = t("chat.system.details");
      details.appendChild(summary);

      const reasonRow = document.createElement("p");
      reasonRow.className = "zirc-system-event-reason";
      const reasonLabel = document.createElement("span");
      reasonLabel.textContent = t("chat.system.server_reason") + ": ";
      const reasonNode = document.createElement("code");
      reasonNode.setAttribute("dir", "auto");
      reasonNode.textContent = reason;
      reasonRow.appendChild(reasonLabel);
      reasonRow.appendChild(reasonNode);
      details.appendChild(reasonRow);
      content.appendChild(details);
    }

    return content;
  }

  function isNetsplitQuit(msg) {
    const detail = systemEventDetail(msg).toLowerCase();
    const text =
      typeof msg.plainText === "string"
        ? msg.plainText.toLowerCase()
        : typeof msg.text === "string"
          ? msg.text.toLowerCase()
          : "";
    const haystack = detail + " " + text;
    return (
      haystack.indexOf("split") >= 0 ||
      haystack.indexOf(".net") >= 0 ||
      haystack.indexOf("netsplit") >= 0
    );
  }

  function formatSystemGroupLabel(type, count) {
    if (type === "join") return t("chat.system.join", { count: count });
    if (type === "part") return t("chat.system.part", { count: count });
    return t("chat.system.netsplit", { count: count });
  }

  function sendIpc(payload) {
    try {
      if (typeof CustomEvent === "function") {
        document.dispatchEvent(
          new CustomEvent("zirc:bridge-out", { detail: payload })
        );
      }
    } catch (_err) {
      // DOM event dispatch is best-effort; the IPC call below still matters.
    }
    if (typeof window.zircBridgeSend === "function") {
      window.zircBridgeSend(payload);
      return;
    }
    const handler =
      window.webkit &&
      window.webkit.messageHandlers &&
      window.webkit.messageHandlers.zirc;
    if (handler && typeof handler.postMessage === "function") {
      handler.postMessage(JSON.stringify(payload));
    }
  }

  function isSafeCssColor(value) {
    if (typeof value !== "string") {
      return false;
    }
    return /^#[0-9a-fA-F]{3,8}$/.test(value);
  }

  function isSafeExternalUrl(url) {
    if (typeof url !== "string") {
      return false;
    }
    const trimmed = url.trim();
    if (trimmed.length === 0 || trimmed.length > 2048 || trimmed !== url) {
      return false;
    }
    const lower = trimmed.toLowerCase();
    if (!(lower.startsWith("https://") || lower.startsWith("http://"))) {
      return false;
    }
    if (/[\s\u0000-\u001F\u007F]/.test(trimmed)) {
      return false;
    }
    // Reject Unicode Bidi controls (same policy as irc-format::sanitize_external_url).
    if (/[\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069]/.test(trimmed)) {
      return false;
    }
    return true;
  }

  function normalizeChannelTarget(text) {
    if (typeof text !== "string") {
      return "";
    }
    const trimmed = text.trim();
    if (trimmed !== text || trimmed.length < 2 || trimmed.length > 256) {
      return "";
    }
    if (!/^[#&]/.test(trimmed)) {
      return "";
    }
    if (/[\s\u0000-\u001F\u007F]/.test(trimmed)) {
      return "";
    }
    return trimmed;
  }

  function normalizeNickTarget(text) {
    if (typeof text !== "string") {
      return "";
    }
    const trimmed = text.trim();
    if (trimmed !== text || trimmed.length === 0 || trimmed.length > 64) {
      return "";
    }
    const nick = trimmed.replace(/^@+/, "");
    if (nick.length === 0) {
      return "";
    }
    if (/[\s\u0000-\u001F\u007F]/.test(nick)) {
      return "";
    }
    return nick;
  }

  function insertMentionIntoComposer(nick) {
    if (typeof nick !== "string" || nick.length === 0) {
      return false;
    }
    const input = document.getElementById("composer-input");
    if (!input) {
      return false;
    }
    const value = typeof input.value === "string" ? input.value : "";
    const start =
      typeof input.selectionStart === "number"
        ? input.selectionStart
        : value.length;
    const end =
      typeof input.selectionEnd === "number" ? input.selectionEnd : value.length;
    const before = value.slice(0, start);
    const after = value.slice(end);
    const hasLeadingSpace = before.length > 0 && !/\s$/.test(before);
    const insertion = (hasLeadingSpace ? " " : "") + "@" + nick + " ";
    input.value = before + insertion + after;
    const caret = (before + insertion).length;
    if (typeof input.setSelectionRange === "function") {
      try {
        input.setSelectionRange(caret, caret);
      } catch (_err) {
        // Selection updates are best-effort on stub DOMs.
      }
    }
    try {
      if (typeof Event === "function") {
        input.dispatchEvent(new Event("input", { bubbles: true }));
      }
    } catch (_err) {
      // Metrics update is best-effort; insertion itself succeeded.
    }
    if (typeof input.focus === "function") {
      input.focus();
    }
    return true;
  }

  function isSafeAvatarUri(uri) {
    if (typeof uri !== "string") {
      return false;
    }
    return uri.startsWith("data:image/svg+xml;");
  }

  function normalizeSenderPrefix(value) {
    if (typeof value !== "string" || value.length !== 1) {
      return "";
    }
    return SENDER_PREFIXES.indexOf(value) >= 0 ? value : "";
  }

  function messageTimestampMs(msg) {
    if (!msg || typeof msg !== "object") return null;
    return typeof msg.timestampMs === "number" && Number.isFinite(msg.timestampMs)
      ? msg.timestampMs
      : null;
  }

  function prefersReducedMotion() {
    try {
      if (typeof window.matchMedia === "function") {
        const media = window.matchMedia("(prefers-reduced-motion: reduce)");
        return Boolean(media && media.matches);
      }
    } catch (_err) {
      // Match-media failures keep the caller's requested behavior.
    }
    return false;
  }

  function getLocalDayKey(timestampMs) {
    if (typeof timestampMs !== "number" || !Number.isFinite(timestampMs)) return "";
    const date = new Date(timestampMs);
    if (Number.isNaN(date.getTime())) return "";
    return (
      String(date.getFullYear()) +
      "-" +
      String(date.getMonth() + 1).padStart(2, "0") +
      "-" +
      String(date.getDate()).padStart(2, "0")
    );
  }

  function formatDateSeparatorLabel(timestampMs) {
    if (typeof timestampMs !== "number" || !Number.isFinite(timestampMs)) return "";
    const date = new Date(timestampMs);
    if (Number.isNaN(date.getTime())) return "";
    const now = new Date();
    const dayStart = new Date(
      date.getFullYear(),
      date.getMonth(),
      date.getDate()
    ).getTime();
    const todayStart = new Date(
      now.getFullYear(),
      now.getMonth(),
      now.getDate()
    ).getTime();
    const diffDays = Math.round((todayStart - dayStart) / MS_PER_DAY);
    if (diffDays === 0) return t("chat.date.today");
    if (diffDays === 1) return t("chat.date.yesterday");
    return (
      String(date.getDate()).padStart(2, "0") +
      "." +
      String(date.getMonth() + 1).padStart(2, "0") +
      "." +
      String(date.getFullYear())
    );
  }

  function unreadSeparatorLabel(msg) {
    if (msg && typeof msg.unreadSeparator === "string") {
      const trimmed = msg.unreadSeparator.trim();
      if (trimmed.length > 0) return trimmed;
    }
    return t("chat.new_messages");
  }

  function isMessageAfterReadMarker(message, readMarker) {
    if (!message || readMarker === null || readMarker === undefined || readMarker === "") {
      return false;
    }
    const candidate = message.id !== undefined && message.id !== null ? String(message.id) : "";
    const marker = String(readMarker);
    if (!/^[0-9]+$/.test(candidate) || !/^[0-9]+$/.test(marker)) {
      return false;
    }
    try {
      return BigInt(candidate) > BigInt(marker);
    } catch (_err) {
      return Number(candidate) > Number(marker);
    }
  }

  function isEngineCoalesced(msg, isFirst) {
    if (isFirst || !msg) {
      return false;
    }
    if (msg.kind === "system" || msg.kind === "action" || msg.replyTo) {
      return false;
    }
    return msg.coalesced === true;
  }

  /**
   * Renders a list of semantic TextSpan objects into safe DOM nodes.
   * Expected span shape:
   *   { kind?: "text"|"url"|"channel"|"mention", text: string,
   *     bold?: bool, italic?: bool, underline?: bool,
   *     strikethrough?: bool, monospace?: bool, fg?: "#rrggbb",
   *     bg?: "#rrggbb", url?: string }
   *
   * All text is inserted with createTextNode() only; channel/mention/URL
   * interactions are emitted as IPC commands and never navigate the WebView.
   */
  function countEmojiSegments(text) {
    if (typeof text !== "string" || text.trim().length === 0) return 0;
    const clean = text.replace(/\s/g, "");
    if (!clean) return 0;
    if (typeof Intl === "object" && typeof Intl.Segmenter === "function") {
      const segmenter = new Intl.Segmenter(undefined, { granularity: "grapheme" });
      const segments = Array.from(segmenter.segment(clean), (entry) => entry.segment);
      if (segments.every((segment) => /\p{Extended_Pictographic}/u.test(segment))) return segments.length;
      return -1;
    }
    const segments = Array.from(clean);
    if (segments.every((segment) => /\p{Extended_Pictographic}/u.test(segment))) return segments.length;
    return -1;
  }

  function renderTextSpans(container, spans) {
    if (!Array.isArray(spans)) {
      return;
    }
    for (let i = 0; i < spans.length; i += 1) {
      const span = spans[i];
      if (!span || typeof span.text !== "string" || span.text.length === 0) {
        continue;
      }

      const kind = typeof span.kind === "string" ? span.kind.toLowerCase() : "";
      let node = null;

      if (kind === "channel") {
        const channel = normalizeChannelTarget(span.text);
        if (channel) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "zirc-link-channel";
          btn.setAttribute("data-channel", channel);
          btn.setAttribute("aria-label", t("chat.link.channel_aria", { channel: channel }));
          btn.setAttribute("title", t("chat.link.channel_title", { channel: channel }));
          btn.appendChild(document.createTextNode(span.text));
          btn.addEventListener("click", function () {
            sendIpc({ type: "join_channel", payload: { name: channel } });
          });
          node = btn;
        }
      } else if (kind === "mention") {
        const nick = normalizeNickTarget(span.text);
        if (nick) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.className = "zirc-link-nick";
          btn.setAttribute("data-nick", nick);
          btn.setAttribute("dir", "auto");
          btn.setAttribute("aria-label", t("chat.link.mention_aria", { nick: nick }));
          btn.setAttribute("title", t("chat.link.mention_title"));
          btn.appendChild(document.createTextNode(span.text));
          btn.addEventListener("click", function (event) {
            // Shift+click inserts a mention into the composer; plain click opens a DM.
            if (event && event.shiftKey && insertMentionIntoComposer(nick)) {
              return;
            }
            sendIpc({ type: "open_dm", payload: { nick: nick } });
          });
          node = btn;
        }
      } else if (span.url && isSafeExternalUrl(span.url)) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "zirc-link";
        btn.setAttribute("data-url", span.url);
        btn.setAttribute("title", span.url);
        btn.appendChild(document.createTextNode(span.text));
        btn.addEventListener("click", function () {
          sendIpc({ type: "OpenExternalUrl", url: span.url });
        });
        node = btn;
      }

      if (!node) {
        const el = document.createElement("span");
        el.appendChild(document.createTextNode(span.text));
        node = el;
      }

      if (span.bold) {
        node.classList.add("zirc-bold");
      }
      if (span.italic) {
        node.classList.add("zirc-italic");
      }
      if (span.underline) {
        node.classList.add("zirc-underline");
      }
      if (span.strikethrough) {
        node.classList.add("zirc-strike");
      }
      if (span.monospace) {
        node.classList.add("zirc-mono");
      }
      if (isSafeCssColor(span.fg)) {
        node.style.color = span.fg;
      }
      if (isSafeCssColor(span.bg)) {
        node.style.backgroundColor = span.bg;
      }

      container.appendChild(node);
    }
  }

  function createAvatarElement(nick, avatarDataUri) {
    const wrapper = document.createElement("div");
    wrapper.className = "zirc-avatar";
    wrapper.setAttribute("aria-hidden", "true");

    if (isSafeAvatarUri(avatarDataUri)) {
      const img = document.createElement("img");
      img.className = "zirc-avatar-img";
      img.src = avatarDataUri;
      img.alt = "";
      img.width = 36;
      img.height = 36;
      wrapper.appendChild(img);
    } else {
      const initial =
        typeof nick === "string" && nick.length > 0
          ? nick.charAt(0).toUpperCase()
          : "?";
      wrapper.appendChild(document.createTextNode(initial));
    }

    return wrapper;
  }

  function createReactionsRow(reactions, msgId) {
    const row = document.createElement("div");
    row.className = "zirc-reactions";
    row.setAttribute("role", "group");
    row.setAttribute("aria-label", t("chat.reactions"));

    if (!Array.isArray(reactions)) {
      return row;
    }
    const add = document.createElement("button");
    add.type = "button";
    add.className = "zirc-reaction zirc-reaction-add";
    add.setAttribute("aria-label", t("chat.reaction_add"));
    add.appendChild(document.createTextNode("+"));
    add.addEventListener("click", function () {
      if (window.zircEmoji && typeof window.zircEmoji.openReactionPicker === "function") {
        window.zircEmoji.openReactionPicker(msgId);
      }
    });
    row.appendChild(add);

    for (let i = 0; i < reactions.length; i += 1) {
      const reaction = reactions[i];
      if (!reaction || typeof reaction.emoji !== "string") {
        continue;
      }
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "zirc-reaction";
      btn.setAttribute("aria-pressed", reaction.reacted ? "true" : "false");
      btn.appendChild(
        document.createTextNode(
          reaction.emoji + " " + String(reaction.count || 0)
        )
      );
      btn.addEventListener("click", function () {
        sendIpc({
          type: "ToggleReaction",
          msgId: msgId,
          emoji: reaction.emoji,
        });
      });
      row.appendChild(btn);
    }

    return row;
  }

  function createSeparator(className, label) {
    const sep = document.createElement("div");
    sep.className = "zirc-separator " + className;
    sep.setAttribute("role", "separator");
    const span = document.createElement("span");
    span.appendChild(document.createTextNode(label));
    sep.appendChild(span);
    return sep;
  }

  class ZircChatView {
    constructor(options) {
      this.scroller = options.scroller;
      this.list = options.list;
      this.typingBar = options.typingBar || null;
      this.jumpButton = options.jumpButton || null;
      this.liveRegion = options.liveRegion || null;
      this.onJumpToBottom =
        typeof options.onJumpToBottom === "function"
          ? options.onJumpToBottom
          : null;
      this.maxNodes =
        typeof options.maxNodes === "number" && options.maxNodes >= 50
          ? options.maxNodes
          : DEFAULT_MAX_DOM_MESSAGES;

      this.pendingNewCount = 0;
      this.liveQueue = [];
      this.liveTimer = null;
      this.lastMsgMeta = null;
      this.systemEventsMode =
        normalizeSystemEventsMode(options.systemEventsMode) ||
        DEFAULT_SYSTEM_EVENTS_MODE;
      this.activityByNick = new Map();
      this.systemGroups = [];
      this.activeSystemGroup = null;
      this.systemEventCount = 0;
      this.originalTextById = new Map();
      this.typingNicks = [];

      this.hasMoreBefore = true;
      this.loadingHistory = false;
      this.lastDateKey = null;
      this.historyLoadingEl = null;
      this.historyEndEl = null;
      this.atBottom = true;
      this.highlightTimer = null;
      this.highlightedNode = null;

      this.ensureHistorySentinels();
      this.bindEvents();
      this.localeHandler = () => this.refreshLocale();
      if (typeof document !== "undefined" && typeof document.addEventListener === "function") {
        document.addEventListener("zirc:locale-changed", this.localeHandler);
      }
    }

    refreshLocale() {
      this.updateJumpButton();
      if (this.historyLoadingEl) {
        this.historyLoadingEl.setAttribute("aria-label", t("chat.history_loading"));
      }
      if (this.historyEndEl) {
        this.historyEndEl.textContent = t("chat.history_end");
      }
      if (this.typingBar) this.setTypingUsers(this.typingNicks || []);
      if (this.list) {
        const dates = this.list.querySelectorAll(".zirc-separator.is-date");
        for (let i = 0; i < dates.length; i += 1) {
          const node = dates[i];
          if (typeof node.__zircDateMs === "number" && node.firstChild) {
            node.firstChild.textContent = formatDateSeparatorLabel(node.__zircDateMs);
          }
        }
        const deliveries = this.list.querySelectorAll(".zirc-delivery");
        for (let i = 0; i < deliveries.length; i += 1) {
          const node = deliveries[i];
          const state = node.getAttribute("data-delivery") || "";
          const label = node.querySelector(".zirc-delivery-label");
          if (state === "pending") {
            node.setAttribute("aria-label", t("chat.delivery.pending_aria"));
            if (label) label.textContent = t("chat.delivery.pending");
          } else if (state === "failed") {
            node.setAttribute("aria-label", t("chat.delivery.failed_aria"));
            if (label) label.textContent = t("chat.delivery.failed");
            const retry = node.querySelector(".zirc-delivery-retry");
            if (retry) {
              retry.textContent = t("chat.delivery.retry");
              retry.setAttribute("aria-label", t("chat.delivery.retry_aria"));
            }
          } else if (state === "sent") {
            node.setAttribute("aria-label", t("chat.delivery.sent_aria"));
            if (label) label.textContent = t("chat.delivery.sent");
          }
        }
        const reactionRows = this.list.querySelectorAll(".zirc-reactions");
        for (let i = 0; i < reactionRows.length; i += 1) {
          reactionRows[i].setAttribute("aria-label", t("chat.reactions"));
        }
        const channelLinks = this.list.querySelectorAll(".zirc-link-channel");
        for (let i = 0; i < channelLinks.length; i += 1) {
          const channel = channelLinks[i].getAttribute("data-channel") || "";
          channelLinks[i].setAttribute("aria-label", t("chat.link.channel_aria", { channel: channel }));
          channelLinks[i].setAttribute("title", t("chat.link.channel_title", { channel: channel }));
        }
        const nickLinks = this.list.querySelectorAll(".zirc-link-nick");
        for (let i = 0; i < nickLinks.length; i += 1) {
          const nick = nickLinks[i].getAttribute("data-nick") || "";
          nickLinks[i].setAttribute("aria-label", t("chat.link.mention_aria", { nick: nick }));
          nickLinks[i].setAttribute("title", t("chat.link.mention_title"));
        }
      }
      for (let i = 0; i < this.systemGroups.length; i += 1) {
        this.updateSystemGroup(this.systemGroups[i]);
      }
    }

    bindEvents() {
      if (this.scroller) {
        this.scroller.addEventListener("scroll", () => {
          this.handleScroll();
        });
      }
      if (this.jumpButton) {
        this.jumpButton.addEventListener("click", () => {
          this.jumpToBottom({ smooth: true });
        });
      }
    }

    handleScroll() {
      const near = this.isNearBottom();
      if (near) {
        const hadPending = this.pendingNewCount > 0;
        const hadUnread = this.hasUnreadSeparator();
        if (hadPending) {
          this.resetJumpButton();
        }
        const wasAtBottom = this.atBottom;
        this.atBottom = true;
        if (
          !wasAtBottom &&
          (hadPending || hadUnread) &&
          typeof this.onJumpToBottom === "function"
        ) {
          try {
            this.onJumpToBottom();
          } catch (_err) {
            // Reaching the bottom must never break scrolling.
          }
        }
      } else {
        this.atBottom = false;
      }
      this.maybeRequestOlderHistory();
    }

    hasUnreadSeparator() {
      if (!this.list) return false;
      return Boolean(this.list.querySelector(".zirc-separator.is-unread"));
    }

    isNearBottom() {
      if (!this.scroller) {
        return true;
      }
      const distance =
        this.scroller.scrollHeight -
        this.scroller.scrollTop -
        this.scroller.clientHeight;
      return distance <= AUTOSCROLL_THRESHOLD_PX;
    }

    scrollToBottom(behavior) {
      if (!this.scroller) {
        return;
      }
      const smooth =
        behavior === "smooth" && !prefersReducedMotion();
      if (
        smooth &&
        typeof this.scroller.scrollTo === "function"
      ) {
        try {
          this.scroller.scrollTo({
            top: this.scroller.scrollHeight,
            behavior: "smooth",
          });
          return;
        } catch (_err) {
          // Fall through to instant scrolling below.
        }
      }
      this.scroller.scrollTop = this.scroller.scrollHeight;
    }

    jumpToBottom(options) {
      const smooth = Boolean(options && options.smooth);
      const notify = !(options && options.notify === false);
      this.scrollToBottom(smooth ? "smooth" : "auto");
      this.resetJumpButton();
      this.atBottom = true;
      if (notify && typeof this.onJumpToBottom === "function") {
        try {
          this.onJumpToBottom();
        } catch (_err) {
          // UI notification is best-effort.
        }
      }
    }

    updateJumpButton() {
      if (!this.jumpButton) {
        return;
      }
      if (this.pendingNewCount > 0) {
        const displayCount =
          this.pendingNewCount > PENDING_DISPLAY_CAP
            ? String(PENDING_DISPLAY_CAP) + "+"
            : String(this.pendingNewCount);
        const label = t("chat.jump_bottom_new", { count: displayCount });
        this.jumpButton.hidden = false;
        this.jumpButton.textContent = label;
        if (typeof this.jumpButton.setAttribute === "function") {
          this.jumpButton.setAttribute("aria-label", label);
        }
      } else {
        this.jumpButton.hidden = true;
        this.jumpButton.textContent = t("chat.jump_bottom");
        if (typeof this.jumpButton.setAttribute === "function") {
          this.jumpButton.setAttribute("aria-label", t("chat.jump_bottom"));
        }
      }
    }

    resetJumpButton() {
      this.pendingNewCount = 0;
      this.updateJumpButton();
    }

    isProtectedNode(node) {
      if (!node || node.nodeType !== 1 || !node.classList) return false;
      return (
        node.classList.contains("zirc-history-loading") ||
        node.classList.contains("zirc-history-end")
      );
    }

    containsActiveElement(node) {
      if (!node || !document.activeElement) return false;
      const active = document.activeElement;
      if (active === node) return true;
      if (typeof node.contains === "function") return node.contains(active);
      return false;
    }

    ensureHistorySentinels() {
      if (!this.list) return;
      if (!this.historyLoadingEl) {
        const loading = document.createElement("div");
        loading.className = "zirc-history-loading";
        loading.setAttribute("role", "status");
        loading.setAttribute("aria-label", t("chat.history_loading"));
        loading.hidden = !this.loadingHistory;
        this.historyLoadingEl = loading;
      }
      if (!this.historyLoadingEl.parentNode) {
        this.list.insertBefore(this.historyLoadingEl, this.list.firstChild);
      }
      if (!this.historyEndEl) {
        const end = document.createElement("div");
        end.className = "zirc-history-end";
        end.setAttribute("role", "note");
        end.appendChild(document.createTextNode(t("chat.history_end")));
        end.hidden = true;
        this.historyEndEl = end;
      }
      if (!this.historyEndEl.parentNode) {
        this.list.insertBefore(this.historyEndEl, this.historyLoadingEl.nextSibling);
      }
      this.updateHistorySentinels();
    }

    updateHistorySentinels() {
      if (!this.list) return;
      const prevHeight = this.scroller ? this.scroller.scrollHeight : 0;
      const prevTop = this.scroller ? this.scroller.scrollTop : 0;
      if (this.historyLoadingEl) {
        this.historyLoadingEl.hidden = !this.loadingHistory;
      }
      if (this.historyEndEl) {
        const hasMessages = this.list.querySelectorAll(".zirc-message").length > 0;
        this.historyEndEl.hidden = !(hasMessages && !this.hasMoreBefore);
      }
      if (this.scroller) {
        const delta = this.scroller.scrollHeight - prevHeight;
        if (delta !== 0) {
          this.scroller.scrollTop = Math.max(0, prevTop + delta);
        }
      }
    }

    setHistoryLoading(loading) {
      const next = Boolean(loading);
      if (this.loadingHistory === next) {
        if (this.historyLoadingEl) {
          this.historyLoadingEl.hidden = !next;
        }
        return;
      }
      this.loadingHistory = next;
      this.updateHistorySentinels();
    }

    setHasMoreBefore(value) {
      const next = Boolean(value);
      const changed = this.hasMoreBefore !== next;
      this.hasMoreBefore = next;
      if (!next && this.loadingHistory) {
        this.loadingHistory = false;
      }
      if (changed || this.historyEndEl) {
        this.updateHistorySentinels();
      }
    }

    clearUnreadSeparator() {
      if (!this.list) return;
      const nodes = this.list.querySelectorAll(".zirc-separator.is-unread");
      for (let i = nodes.length - 1; i >= 0; i -= 1) {
        const node = nodes[i];
        if (node && node.parentNode === this.list) {
          this.list.removeChild(node);
        }
      }
    }

    resetHistoryState(options) {
      const hasMoreBefore =
        options && typeof options.hasMoreBefore === "boolean"
          ? options.hasMoreBefore
          : true;
      this.hasMoreBefore = hasMoreBefore;
      this.loadingHistory = false;
      this.lastDateKey = null;
      this.pendingNewCount = 0;
      this.updateJumpButton();
      this.clearUnreadSeparator();
      this.updateHistorySentinels();
    }

    oldestRenderedMessageId() {
      if (!this.list) return null;
      const first = this.list.querySelector(".zirc-message");
      if (!first) return null;
      const id = first.getAttribute("data-msg-id");
      return id && id.length > 0 ? id : null;
    }

    maybeRequestOlderHistory() {
      if (!this.scroller || !this.list) return;
      if (!this.hasMoreBefore || this.loadingHistory) return;
      if (this.scroller.scrollTop > HISTORY_SCROLL_THRESHOLD_PX) return;
      const payload = { limit: HISTORY_PAGE_LIMIT };
      const anchor = this.oldestRenderedMessageId();
      if (anchor) payload.anchor = anchor;
      this.setHistoryLoading(true);
      sendIpc({ type: "jump_to_message", payload: payload });
    }

    firstContentNode() {
      if (!this.list) return null;
      let node = this.list.firstChild;
      while (node && this.isProtectedNode(node)) {
        node = node.nextSibling;
      }
      return node;
    }

    findLeadingDateSeparator() {
      let node = this.list ? this.list.firstChild : null;
      let lastDate = null;
      while (node) {
        if (node.nodeType === 1 && node.classList) {
          if (node.classList.contains("zirc-message")) {
            return lastDate;
          }
          if (
            node.classList.contains("zirc-separator") &&
            node.classList.contains("is-date")
          ) {
            lastDate = node;
          }
        }
        node = node.nextSibling;
      }
      return lastDate;
    }

    collectRenderedKeys() {
      const ids = new Set();
      const serverIds = new Set();
      if (!this.list) return { ids: ids, serverIds: serverIds };
      const nodes = this.list.querySelectorAll(".zirc-message");
      for (let i = 0; i < nodes.length; i += 1) {
        const node = nodes[i];
        const id = node.getAttribute("data-msg-id");
        if (id) ids.add(id);
        const serverId = node.getAttribute("data-server-msgid");
        if (serverId) serverIds.add(serverId);
      }
      return { ids: ids, serverIds: serverIds };
    }

    enqueueLiveAnnouncement(text) {
      if (!this.liveRegion || typeof text !== "string" || text.length === 0) {
        return;
      }
      this.liveQueue.push(text);
      if (this.liveTimer !== null) {
        return;
      }
      this.liveTimer = window.setTimeout(() => {
        const batch = this.liveQueue.splice(0, this.liveQueue.length);
        this.liveTimer = null;
        if (batch.length === 1) {
          this.liveRegion.textContent = batch[0];
        } else if (batch.length > 1) {
          this.liveRegion.textContent = t("chat.live.batch", { count: batch.length });
        }
      }, ARIA_LIVE_DEBOUNCE_MS);
    }

    shouldCoalesce(msg) {
      if (!this.lastMsgMeta || msg.replyTo) {
        return false;
      }
      if (msg.kind === "system" || msg.kind === "action") {
        return false;
      }
      // Authoritative decision comes from the engine payload.
      if (typeof msg.coalesced === "boolean") {
        return msg.coalesced;
      }
      // Fallback for legacy payloads without the engine flag.
      return (
        this.lastMsgMeta.author === msg.author &&
        typeof msg.timestampMs === "number" &&
        typeof this.lastMsgMeta.timestampMs === "number" &&
        Math.floor(msg.timestampMs / MS_PER_DAY) ===
          Math.floor(this.lastMsgMeta.timestampMs / MS_PER_DAY) &&
        msg.timestampMs - this.lastMsgMeta.timestampMs <= FALLBACK_COALESCE_WINDOW_MS
      );
    }

    rememberMessageText(msg) {
      if (!msg || msg.id === undefined || msg.id === null || msg.id === "") {
        return;
      }
      const text = messageOriginalText(msg);
      if (text) {
        this.originalTextById.set(String(msg.id), text);
      }
    }

    createDeliveryIndicator(msgId, state) {
      const wrapper = document.createElement("div");
      wrapper.setAttribute("data-delivery", state);
      if (state === "pending") {
        wrapper.className = "zirc-delivery zirc-delivery-pending";
        wrapper.setAttribute("role", "status");
        wrapper.setAttribute("aria-label", t("chat.delivery.pending_aria"));
        const spinner = document.createElement("span");
        spinner.className = "zirc-delivery-spinner";
        spinner.setAttribute("aria-hidden", "true");
        wrapper.appendChild(spinner);
        const label = document.createElement("span");
        label.className = "zirc-delivery-label";
        label.textContent = t("chat.delivery.pending");
        wrapper.appendChild(label);
        return wrapper;
      }
      if (state === "failed") {
        wrapper.className = "zirc-delivery zirc-delivery-failed";
        wrapper.setAttribute("role", "status");
        wrapper.setAttribute("aria-label", t("chat.delivery.failed_aria"));
        const iconHolder = document.createElement("span");
        iconHolder.className = "zirc-delivery-icon";
        iconHolder.setAttribute("aria-hidden", "true");
        const icons = window.zircIcons;
        if (icons && typeof icons.icon === "function") {
          try {
            iconHolder.appendChild(icons.icon("warning", 12));
          } catch (_err) {
            // Icon rendering must never break delivery state rendering.
          }
        }
        wrapper.appendChild(iconHolder);
        const label = document.createElement("span");
        label.className = "zirc-delivery-label";
        label.textContent = t("chat.delivery.failed");
        wrapper.appendChild(label);
        const retry = document.createElement("button");
        retry.type = "button";
        retry.className = "zirc-delivery-retry";
        retry.textContent = t("chat.delivery.retry");
        retry.setAttribute("aria-label", t("chat.delivery.retry_aria"));
        retry.addEventListener("click", (event) => {
          if (event && typeof event.stopPropagation === "function") {
            event.stopPropagation();
          }
          this.retryMessage(msgId);
        });
        wrapper.appendChild(retry);
        return wrapper;
      }
      wrapper.className = "zirc-delivery zirc-delivery-sent";
      wrapper.setAttribute("aria-label", t("chat.delivery.sent_aria"));
      const iconHolder = document.createElement("span");
      iconHolder.className = "zirc-delivery-icon";
      iconHolder.setAttribute("aria-hidden", "true");
      const icons = window.zircIcons;
      if (icons && typeof icons.icon === "function") {
        try {
          iconHolder.appendChild(icons.icon("check", 12));
        } catch (_err) {
          // Icon rendering must never break delivery state rendering.
        }
      }
      wrapper.appendChild(iconHolder);
      const label = document.createElement("span");
      label.className = "zirc-delivery-label";
      label.textContent = t("chat.delivery.sent");
      wrapper.appendChild(label);
      return wrapper;
    }

    updateDelivery(msgId, state, serverMsgid) {
      if (!this.list) {
        return false;
      }
      const id = msgId !== undefined && msgId !== null ? String(msgId) : "";
      const delivery = normalizeDelivery(state);
      if (!id || !delivery) {
        return false;
      }
      const nodes = this.list.querySelectorAll(".zirc-message");
      let article = null;
      for (let i = 0; i < nodes.length; i += 1) {
        const node = nodes[i];
        if (node.getAttribute("data-msg-id") === id) {
          article = node;
          break;
        }
      }
      if (!article) {
        return false;
      }
      article.setAttribute("data-delivery", delivery);
      if (typeof serverMsgid === "string" && serverMsgid.length > 0) {
        article.setAttribute("data-server-msgid", serverMsgid);
      }
      const body = article.querySelector(".zirc-message-body");
      if (!body) {
        return false;
      }
      const next = this.createDeliveryIndicator(id, delivery);
      const existing = body.querySelector(".zirc-delivery");
      if (existing && existing.parentNode === body) {
        body.replaceChild(next, existing);
      } else {
        body.appendChild(next);
      }
      return true;
    }

    clearSearchHighlight() {
      if (this.highlightTimer !== null) {
        clearTimeout(this.highlightTimer);
        this.highlightTimer = null;
      }
      if (this.highlightedNode && this.highlightedNode.classList) {
        this.highlightedNode.classList.remove("is-highlight");
      }
      this.highlightedNode = null;
    }

    highlightMessage(msgId, durationMs = 1500) {
      const id = msgId !== undefined && msgId !== null ? String(msgId) : "";
      if (!this.list || !id) {
        return false;
      }
      const nodes = this.list.querySelectorAll(".zirc-message");
      let target = null;
      for (let i = 0; i < nodes.length; i += 1) {
        if (
          nodes[i].getAttribute("data-msg-id") === id ||
          nodes[i].getAttribute("data-server-msgid") === id
        ) {
          target = nodes[i];
          break;
        }
      }
      if (!target) {
        return false;
      }
      this.clearSearchHighlight();
      target.classList.add("is-highlight");
      this.highlightedNode = target;
      const duration =
        typeof durationMs === "number" && Number.isFinite(durationMs) && durationMs > 0
          ? durationMs
          : 1500;
      const behavior = prefersReducedMotion() ? "auto" : "smooth";
      if (typeof target.scrollIntoView === "function") {
        try {
          target.scrollIntoView({ block: "center", behavior: behavior });
        } catch (_err) {
          target.scrollIntoView();
        }
      }
      this.highlightTimer = setTimeout(() => {
        if (target.classList) target.classList.remove("is-highlight");
        if (this.highlightedNode === target) this.highlightedNode = null;
        this.highlightTimer = null;
      }, duration);
      return true;
    }

    retryMessage(msgId) {
      const id = msgId !== undefined && msgId !== null ? String(msgId) : "";
      let text = id ? this.originalTextById.get(id) || "" : "";
      if (!text && this.list && id) {
        const nodes = this.list.querySelectorAll(".zirc-message");
        for (let i = 0; i < nodes.length; i += 1) {
          if (nodes[i].getAttribute("data-msg-id") !== id) {
            continue;
          }
          const content = nodes[i].querySelector(".zirc-message-text");
          if (content && typeof content.textContent === "string") {
            text = content.textContent;
          }
          break;
        }
      }
      text = String(text || "").trim();
      if (!text) {
        return false;
      }
      sendIpc({
        type: "send_message",
        payload: { text: text },
      });
      return true;
    }

    buildMessageElement(msg, coalesced) {
      const isSystem = msg.kind === "system";
      const isAction = msg.kind === "action";
      const deliveryState = isSystem ? "" : normalizeDelivery(msg.delivery);
      if (deliveryState) {
        this.rememberMessageText(msg);
      }
      const systemEvent = isSystem ? normalizeSystemEvent(msg) : "";
      const isKick = systemEvent === "kick";
      const grouped = Boolean(coalesced) && !isSystem && !isAction;
      const article = document.createElement("article");
      if (isSystem) {
        article.className = isKick
          ? "zirc-message zirc-message-system zirc-message-kick"
          : "zirc-message zirc-message-system";
        if (systemEvent === "quit" && !isKick) {
          article.classList.add("zirc-message-quit");
        }
      } else {
        article.className = grouped
          ? "zirc-message is-grouped"
          : "zirc-message";
      }
      if (msg.id) {
        article.setAttribute("data-msg-id", String(msg.id));
      }
      if (typeof msg.serverMsgId === "string" && msg.serverMsgId.length > 0) {
        article.setAttribute("data-server-msgid", msg.serverMsgId);
      }
      const messageTs = messageTimestampMs(msg);
      if (messageTs !== null) {
        article.__zircTimestampMs = messageTs;
        article.__zircDayKey = getLocalDayKey(messageTs);
      }
      if (isSystem && systemEvent) {
        article.setAttribute("data-system-event", systemEvent);
        article.__zircSystemEvent = {
          event: systemEvent,
          nick: typeof msg.author === "string" ? msg.author : "",
          timestampMs:
            typeof msg.timestampMs === "number" ? msg.timestampMs : Date.now(),
        };
      }

      if (msg.replyTo) {
        const replyTargetId =
          typeof msg.replyTo.id === "string" && msg.replyTo.id.length > 0
            ? msg.replyTo.id
            : typeof msg.replyToId === "string" && msg.replyToId.length > 0
              ? msg.replyToId
              : "";
        const reply = document.createElement(replyTargetId ? "button" : "div");
        reply.className = "zirc-reply-preview";
        if (replyTargetId) {
          reply.type = "button";
          reply.setAttribute("data-reply-target", replyTargetId);
          reply.addEventListener("click", () => {
            if (!this.highlightMessage(replyTargetId, 1500)) {
              sendIpc({
                type: "jump_to_message",
                payload: {
                  anchor: replyTargetId,
                  limit: HISTORY_PAGE_LIMIT,
                },
              });
            }
          });
        }
        const preview =
          typeof msg.replyTo.preview === "string" ? msg.replyTo.preview : "";
        reply.appendChild(
          document.createTextNode(
            "\u21b3 " + String(msg.replyTo.author || "") + ": " + preview
          )
        );
        article.appendChild(reply);
      }

      const row = document.createElement("div");
      row.className = "zirc-message-row";

      if (isSystem || grouped) {
        const spacer = document.createElement("div");
        spacer.className = "zirc-avatar-spacer";
        spacer.setAttribute("aria-hidden", "true");
        row.appendChild(spacer);
      } else {
        // Classic density hides the avatar via CSS and uses the gutter time
        // column instead; keeping the node lets density switch without a
        // full timeline re-render.
        row.appendChild(createAvatarElement(msg.author, msg.avatarDataUri));
      }

      // Gutter timestamp: always present for classic IRC density (including
      // coalesced, reply and reaction messages); hidden otherwise.
      if (msg.timeLabel) {
        const gutterTime = document.createElement("time");
        gutterTime.className = "zirc-message-gutter-time";
        gutterTime.appendChild(document.createTextNode(String(msg.timeLabel)));
        row.appendChild(gutterTime);
      }

      const body = document.createElement("div");
      body.className = "zirc-message-body";

      if (!grouped && !isSystem) {
        const header = document.createElement("header");
        header.className = "zirc-message-header";

        const author = document.createElement("span");
        author.className = "zirc-nick";
        author.setAttribute("dir", "auto");
        const authorText = String(msg.author || "");
        const prefix = normalizeSenderPrefix(
          msg.senderPrefix !== undefined ? msg.senderPrefix : msg.prefix
        );
        const displayNick = prefix ? prefix + authorText : authorText;
        author.appendChild(document.createTextNode(displayNick));
        if (displayNick.length > 0) {
          author.setAttribute("title", displayNick);
        }
        if (isSafeCssColor(msg.nickColor)) {
          author.style.color = msg.nickColor;
        }
        header.appendChild(author);

        if (msg.timeLabel) {
          const time = document.createElement("time");
          time.className = "zirc-timestamp";
          time.appendChild(document.createTextNode(String(msg.timeLabel)));
          header.appendChild(time);
        }

        body.appendChild(header);
      }

      if (isSystem && systemEvent === "quit") {
        const line = document.createElement("div");
        line.className = "zirc-system-line";
        line.appendChild(createSystemEventIcon(systemEvent));
        line.appendChild(createQuitEventContent(msg));
        body.appendChild(line);
      } else {
        const content = document.createElement("div");
        content.className = isAction
          ? "zirc-message-text zirc-message-action"
          : "zirc-message-text";
        content.setAttribute("dir", "auto");
        const emojiCount = countEmojiSegments(messageOriginalText(msg));
        const emojiOptions = window.zircEmoji && typeof window.zircEmoji.getOptions === "function"
          ? window.zircEmoji.getOptions()
          : { jumbo: true };
        if (emojiOptions.jumbo !== false && emojiCount >= 1 && emojiCount <= 3) {
          content.classList.add("is-jumbo");
        }
        if (Array.isArray(msg.spans)) {
          renderTextSpans(content, msg.spans);
        } else if (typeof msg.text === "string") {
          content.appendChild(document.createTextNode(msg.text));
        }
        if (isSystem && systemEvent) {
          const line = document.createElement("div");
          line.className = "zirc-system-line";
          line.appendChild(createSystemEventIcon(systemEvent));
          line.appendChild(content);
          body.appendChild(line);
        } else {
          body.appendChild(content);
        }
      }

      if (deliveryState) {
        body.appendChild(
          this.createDeliveryIndicator(
            msg.id !== undefined && msg.id !== null ? String(msg.id) : "",
            deliveryState
          )
        );
      }

      if (Array.isArray(msg.reactions) && msg.reactions.length > 0) {
        body.appendChild(createReactionsRow(msg.reactions, msg.id));
      }

      row.appendChild(body);
      article.appendChild(row);

      if (!isSystem) {
        const openMessageMenu = function (event, clientX, clientY) {
          if (typeof document.dispatchEvent !== "function") return;
          if (typeof CustomEvent !== "function") return;
          document.dispatchEvent(
            new CustomEvent("zirc:message-context-menu", {
              detail: {
                message: msg,
                element: article,
                clientX: clientX,
                clientY: clientY,
              },
            })
          );
        };
        article.setAttribute("tabindex", "-1");
        article.addEventListener("contextmenu", function (event) {
          event.preventDefault();
          openMessageMenu(event, event.clientX, event.clientY);
        });
        article.addEventListener("keydown", function (event) {
          if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
            event.preventDefault();
            openMessageMenu(event, null, null);
          }
        });
      }
      return article;
    }

    isNickActive(nick, eventTimestampMs) {
      const key = typeof nick === "string" ? nick.toLowerCase() : "";
      if (!key) return false;
      const lastActivity = this.activityByNick.get(key);
      if (typeof lastActivity !== "number") return false;
      const eventTs =
        typeof eventTimestampMs === "number" ? eventTimestampMs : Date.now();
      return Math.abs(eventTs - lastActivity) <= SMART_HIDE_WINDOW_MS;
    }

    isSystemEventVisible(meta, mode) {
      if (!meta || typeof meta !== "object") return true;
      const effectiveMode = mode || this.systemEventsMode;
      const event = typeof meta.event === "string" ? meta.event : "";
      if (effectiveMode === "show-all") return true;
      if (event === "kick") return true;
      if (effectiveMode === "hide-all") {
        return !(
          event === "join" ||
          event === "part" ||
          event === "quit" ||
          event === "nick" ||
          event === "mode" ||
          event === "topic"
        );
      }
      // smart-hide: hide join/part for nicks without recent conversation.
      if (event === "join" || event === "part") {
        return this.isNickActive(meta.nick, meta.timestampMs);
      }
      return true;
    }

    recordActivity(msg) {
      if (!msg || msg.kind === "system") return false;
      const nick = typeof msg.author === "string" ? msg.author : "";
      if (!nick) return false;
      const timestampMs =
        typeof msg.timestampMs === "number" ? msg.timestampMs : Date.now();
      const key = nick.toLowerCase();
      const previous = this.activityByNick.get(key);
      if (typeof previous === "number" && previous >= timestampMs) {
        return false;
      }
      this.activityByNick.set(key, timestampMs);
      return true;
    }

    applySystemEventVisibility(element, meta) {
      if (!element || !meta) return;
      element.hidden = !this.isSystemEventVisible(meta);
    }

    updateSystemGroup(group) {
      if (!group || !group.element) return;
      const visibleCount = group.members.filter((member) =>
        this.isSystemEventVisible(member)
      ).length;
      const label = formatSystemGroupLabel(group.type, visibleCount);
      if (group.textNode) {
        group.textNode.textContent = label;
      }
      group.element.hidden = visibleCount === 0;
      group.element.setAttribute("aria-label", label);
    }

    refreshSystemEventVisibility() {
      if (!this.list) return;
      const nodes = this.list.querySelectorAll(".zirc-message-system");
      for (let i = 0; i < nodes.length; i += 1) {
        const node = nodes[i];
        if (node.__zircSystemEvent) {
          this.applySystemEventVisibility(node, node.__zircSystemEvent);
        }
      }
      for (let i = 0; i < this.systemGroups.length; i += 1) {
        const group = this.systemGroups[i];
        if (!group || !group.element) continue;
        if (
          group.element.parentNode &&
          group.element.parentNode !== this.list
        ) {
          continue;
        }
        this.updateSystemGroup(group);
      }
    }

    setSystemEventsMode(mode) {
      const normalized = normalizeSystemEventsMode(mode);
      if (!normalized) return false;
      this.systemEventsMode = normalized;
      this.refreshSystemEventVisibility();
      return true;
    }

    getSystemEventsMode() {
      return this.systemEventsMode;
    }

    appendSystemEvent(msg) {
      const timestampMs =
        typeof msg.timestampMs === "number" ? msg.timestampMs : Date.now();
      const event = normalizeSystemEvent(msg);
      const meta = {
        event: event,
        nick: typeof msg.author === "string" ? msg.author : "",
        timestampMs: timestampMs,
      };
      let groupType = null;
      if (event === "join") groupType = "join";
      else if (event === "part") groupType = "part";
      else if (event === "quit" && isNetsplitQuit(msg)) groupType = "netsplit";

      if (!groupType) {
        this.activeSystemGroup = null;
        const el = this.buildMessageElement(msg, false);
        this.list.appendChild(el);
        this.applySystemEventVisibility(el, meta);
        this.systemEventCount += 1;
        return el;
      }

      const active = this.activeSystemGroup;
      if (
        active &&
        active.type === groupType &&
        active.lastTs <= timestampMs &&
        timestampMs - active.lastTs <= SYSTEM_GROUP_WINDOW_MS
      ) {
        active.members.push(meta);
        active.lastTs = timestampMs;
        if (!active.element) {
          const groupEl = document.createElement("div");
          groupEl.className = "zirc-system-group";
          groupEl.setAttribute("role", "note");
          groupEl.appendChild(
            createSystemEventIcon(groupType === "netsplit" ? "quit" : groupType)
          );
          const textNode = document.createElement("span");
          textNode.className = "zirc-system-group-text";
          groupEl.appendChild(textNode);
          active.element = groupEl;
          active.textNode = textNode;
          const first = active.firstElement;
          if (first && first.parentNode === this.list) {
            this.list.insertBefore(groupEl, first);
          } else {
            this.list.appendChild(groupEl);
          }
          if (first) {
            try {
              this.list.removeChild(first);
            } catch (_err) {
              // First element was already trimmed from the DOM window.
            }
          }
          active.firstElement = null;
          this.systemGroups.push(active);
        }
        this.updateSystemGroup(active);
        return active.element;
      }

      const firstEl = this.buildMessageElement(msg, false);
      this.list.appendChild(firstEl);
      this.applySystemEventVisibility(firstEl, meta);
      this.systemEventCount += 1;
      this.activeSystemGroup = {
        type: groupType,
        members: [meta],
        firstElement: firstEl,
        element: null,
        textNode: null,
        lastTs: timestampMs,
      };
      return firstEl;
    }

    trimOverflowFromTop() {
      const messages = this.list.querySelectorAll(".zirc-message");
      let excess = messages.length - this.maxNodes;
      if (excess <= 0) return;
      let node = this.list.firstChild;
      while (excess > 0 && node) {
        const next = node.nextSibling;
        if (this.isProtectedNode(node)) {
          node = next;
          continue;
        }
        if (this.containsActiveElement(node)) break;
        if (node.classList && node.classList.contains("zirc-message")) {
          excess -= 1;
        }
        this.list.removeChild(node);
        node = next;
      }
    }

    trimOverflowFromBottom() {
      const messages = this.list.querySelectorAll(".zirc-message");
      let excess = messages.length - this.maxNodes;
      if (excess <= 0) return;
      let node = this.list.lastChild;
      while (excess > 0 && node) {
        const previous = node.previousSibling;
        if (this.isProtectedNode(node)) {
          node = previous;
          continue;
        }
        if (this.containsActiveElement(node)) break;
        if (node.classList && node.classList.contains("zirc-message")) {
          excess -= 1;
        }
        this.list.removeChild(node);
        node = previous;
      }
    }

    appendMessage(msg) {
      if (!this.list || !msg) {
        return;
      }
      this.ensureHistorySentinels();
      const stickToBottom = this.isNearBottom();

      const timestampMs = messageTimestampMs(msg);
      const dayKey = timestampMs !== null ? getLocalDayKey(timestampMs) : "";
      const explicitDate =
        typeof msg.dateSeparator === "string" && msg.dateSeparator.length > 0
          ? msg.dateSeparator
          : "";
      if (explicitDate) {
        this.list.appendChild(createSeparator("is-date", explicitDate));
      } else if (dayKey && dayKey !== this.lastDateKey) {
        const label = formatDateSeparatorLabel(timestampMs);
        if (label) {
          const sep = createSeparator("is-date", label);
          sep.__zircDateMs = timestampMs;
          this.list.appendChild(sep);
        }
      }
      if (dayKey) this.lastDateKey = dayKey;
      if (msg.unreadSeparator) {
        const existingUnread = this.list.querySelector(".zirc-separator.is-unread");
        if (!existingUnread) {
          this.list.appendChild(
            createSeparator("is-unread", unreadSeparatorLabel(msg))
          );
        }
      }

      const isSystem = msg.kind === "system";
      if (isSystem) {
        if (normalizeSystemEvent(msg)) {
          this.appendSystemEvent(msg);
        } else {
          this.activeSystemGroup = null;
          const systemEl = this.buildMessageElement(msg, false);
          this.list.appendChild(systemEl);
          this.systemEventCount += 1;
        }
      } else {
        this.activeSystemGroup = null;
        const coalesced = this.shouldCoalesce(msg);
        const el = this.buildMessageElement(msg, coalesced);
        this.list.appendChild(el);
        const activityChanged = this.recordActivity(msg);
        if (activityChanged && this.systemEventCount > 0) {
          this.refreshSystemEventVisibility();
        }
        if (msg.kind === "action" || msg.replyTo) {
          this.lastMsgMeta = null;
        } else {
          this.lastMsgMeta = {
            author: msg.author,
            timestampMs: msg.timestampMs,
          };
        }
      }
      this.trimOverflowFromTop();

      if (stickToBottom) {
        this.scrollToBottom();
        this.atBottom = true;
      } else {
        this.atBottom = false;
        if (this.pendingNewCount < PENDING_INTERNAL_CAP) {
          this.pendingNewCount += 1;
        }
        this.updateJumpButton();
      }

      if (msg.author && typeof msg.plainText === "string") {
        this.enqueueLiveAnnouncement(msg.author + ": " + msg.plainText);
      }
    }

    prependHistory(messages) {
      if (!this.list || !Array.isArray(messages) || messages.length === 0) {
        return;
      }
      this.ensureHistorySentinels();
      const prevHeight = this.scroller ? this.scroller.scrollHeight : 0;
      const prevTop = this.scroller ? this.scroller.scrollTop : 0;
      const rendered = this.collectRenderedKeys();
      const firstExisting = this.list.querySelector(".zirc-message");
      const firstExistingDayKey =
        firstExisting && firstExisting.__zircDayKey
          ? firstExisting.__zircDayKey
          : "";
      const existingLeadingDateSep = this.findLeadingDateSeparator();

      const fragment = document.createDocumentFragment();
      let prevDayKey = "";
      let lastPrependedDayKey = "";
      let insertedAny = false;
      for (let i = 0; i < messages.length; i += 1) {
        const message = messages[i];
        if (!message || typeof message !== "object") continue;
        const id = message.id !== undefined && message.id !== null ? String(message.id) : "";
        const serverMsgId =
          typeof message.serverMsgId === "string" ? message.serverMsgId : "";
        if (id && rendered.ids.has(id)) continue;
        if (serverMsgId && rendered.serverIds.has(serverMsgId)) continue;
        if (id) rendered.ids.add(id);
        if (serverMsgId) rendered.serverIds.add(serverMsgId);

        const timestampMs = messageTimestampMs(message);
        const dayKey = timestampMs !== null ? getLocalDayKey(timestampMs) : "";
        const explicitDate =
          typeof message.dateSeparator === "string" && message.dateSeparator.length > 0
            ? message.dateSeparator
            : "";
        if (explicitDate) {
          fragment.appendChild(createSeparator("is-date", explicitDate));
        } else if (dayKey && dayKey !== prevDayKey) {
          const label = formatDateSeparatorLabel(timestampMs);
          if (label) {
            const sep = createSeparator("is-date", label);
            sep.__zircDateMs = timestampMs;
            fragment.appendChild(sep);
          }
        }
        if (dayKey) {
          prevDayKey = dayKey;
          lastPrependedDayKey = dayKey;
        }

        const el = this.buildMessageElement(
          message,
          isEngineCoalesced(message, i === 0)
        );
        if (message.kind === "system") {
          if (el.__zircSystemEvent) {
            this.applySystemEventVisibility(el, el.__zircSystemEvent);
          }
          this.systemEventCount += 1;
        } else {
          this.recordActivity(message);
        }
        fragment.appendChild(el);
        insertedAny = true;
      }
      if (!insertedAny) {
        return;
      }

      const reference = this.firstContentNode();
      this.list.insertBefore(fragment, reference);
      if (
        lastPrependedDayKey &&
        firstExistingDayKey &&
        lastPrependedDayKey === firstExistingDayKey &&
        existingLeadingDateSep &&
        existingLeadingDateSep.parentNode === this.list
      ) {
        this.list.removeChild(existingLeadingDateSep);
      }
      this.trimOverflowFromBottom();

      if (this.scroller) {
        const heightDelta = this.scroller.scrollHeight - prevHeight;
        this.scroller.scrollTop = prevTop + heightDelta;
      }
      this.updateHistorySentinels();
    }

    replaceMessages(messages, options) {
      if (!this.list || !Array.isArray(messages)) {
        return;
      }
      this.clearSearchHighlight();
      const opts = options && typeof options === "object" ? options : {};
      const stickToBottom = this.isNearBottom();
      while (this.list.firstChild) {
        this.list.removeChild(this.list.firstChild);
      }
      this.historyLoadingEl = null;
      this.historyEndEl = null;
      this.ensureHistorySentinels();
      this.lastMsgMeta = null;
      this.lastDateKey = null;
      this.systemGroups = [];
      this.activeSystemGroup = null;
      this.systemEventCount = 0;
      const readMarker =
        opts.readMarker !== undefined && opts.readMarker !== null && opts.readMarker !== ""
          ? opts.readMarker
          : null;
      let unreadIndex = -1;
      for (let i = 0; i < messages.length; i += 1) {
        const message = messages[i];
        if (!message || typeof message !== "object") continue;
        if (unreadIndex < 0 && message.unreadSeparator) {
          unreadIndex = i;
        } else if (unreadIndex < 0 && isMessageAfterReadMarker(message, readMarker)) {
          unreadIndex = i;
        }
      }

      const fragment = document.createDocumentFragment();
      const seenIds = new Set();
      const seenServerIds = new Set();
      let prevDayKey = "";
      for (let i = 0; i < messages.length; i += 1) {
        const message = messages[i];
        if (!message || typeof message !== "object") continue;
        const id = message.id !== undefined && message.id !== null ? String(message.id) : "";
        const serverMsgId =
          typeof message.serverMsgId === "string" ? message.serverMsgId : "";
        if (id && seenIds.has(id)) continue;
        if (serverMsgId && seenServerIds.has(serverMsgId)) continue;
        if (id) seenIds.add(id);
        if (serverMsgId) seenServerIds.add(serverMsgId);

        const timestampMs = messageTimestampMs(message);
        const dayKey = timestampMs !== null ? getLocalDayKey(timestampMs) : "";
        const explicitDate =
          typeof message.dateSeparator === "string" && message.dateSeparator.length > 0
            ? message.dateSeparator
            : "";
        if (explicitDate) {
          fragment.appendChild(createSeparator("is-date", explicitDate));
        } else if (dayKey && dayKey !== prevDayKey) {
          const label = formatDateSeparatorLabel(timestampMs);
          if (label) {
            const sep = createSeparator("is-date", label);
            sep.__zircDateMs = timestampMs;
            fragment.appendChild(sep);
          }
        }
        if (dayKey) {
          prevDayKey = dayKey;
          this.lastDateKey = dayKey;
        }
        if (i === unreadIndex) {
          fragment.appendChild(
            createSeparator("is-unread", unreadSeparatorLabel(message))
          );
        }

        const el = this.buildMessageElement(
          message,
          isEngineCoalesced(message, i === 0)
        );
        if (message.kind === "system") {
          if (el.__zircSystemEvent) {
            this.applySystemEventVisibility(el, el.__zircSystemEvent);
          }
          this.systemEventCount += 1;
        } else {
          this.recordActivity(message);
        }
        fragment.appendChild(el);
      }
      this.list.appendChild(fragment);
      this.trimOverflowFromTop();
      let lastMeta = null;
      for (let i = messages.length - 1; i >= 0; i -= 1) {
        const last = messages[i];
        if (!last) continue;
        if (last.kind === "system") continue;
        if (last.kind === "action" || last.replyTo) {
          lastMeta = null;
        } else {
          lastMeta = { author: last.author, timestampMs: last.timestampMs };
        }
        break;
      }
      this.lastMsgMeta = lastMeta;
      if (typeof opts.hasMoreBefore === "boolean") {
        this.hasMoreBefore = opts.hasMoreBefore;
      }
      this.loadingHistory = false;
      this.updateHistorySentinels();
      if (stickToBottom) {
        this.scrollToBottom();
        this.atBottom = true;
      }
      this.resetJumpButton();
    }

    setTypingUsers(nicks) {
      if (!this.typingBar) {
        return;
      }
      this.typingNicks = Array.isArray(nicks) ? nicks.slice() : [];
      if (!Array.isArray(nicks) || nicks.length === 0) {
        this.typingBar.textContent = "";
        this.typingBar.hidden = true;
        return;
      }
      this.typingNicks = nicks.slice();
      this.typingBar.hidden = false;
      if (nicks.length === 1) {
        this.typingBar.textContent = t("chat.typing.one", { nick: String(nicks[0]) });
      } else if (nicks.length === 2) {
        this.typingBar.textContent = t("chat.typing.two", {
          first: String(nicks[0]),
          second: String(nicks[1]),
        });
      } else {
        this.typingBar.textContent = t("chat.typing.many", { count: nicks.length });
      }
    }

    messageNodeCount() {
      if (!this.list) {
        return 0;
      }
      return this.list.querySelectorAll(".zirc-message").length;
    }
  }

  window.ZircChat = {
    ZircChatView: ZircChatView,
    renderTextSpans: renderTextSpans,
    MAX_DOM_MESSAGES: DEFAULT_MAX_DOM_MESSAGES,
    SYSTEM_GROUP_WINDOW_MS: SYSTEM_GROUP_WINDOW_MS,
    SMART_HIDE_WINDOW_MS: SMART_HIDE_WINDOW_MS,
    AUTOSCROLL_THRESHOLD_PX: AUTOSCROLL_THRESHOLD_PX,
    ARIA_LIVE_DEBOUNCE_MS: ARIA_LIVE_DEBOUNCE_MS,
    HISTORY_SCROLL_THRESHOLD_PX: HISTORY_SCROLL_THRESHOLD_PX,
    HISTORY_PAGE_LIMIT: HISTORY_PAGE_LIMIT,
    MAX_HISTORY_LIMIT: MAX_HISTORY_LIMIT,
  };
})();
