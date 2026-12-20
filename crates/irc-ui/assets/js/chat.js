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

  const DEFAULT_MAX_DOM_MESSAGES = 300;
  const AUTOSCROLL_THRESHOLD_PX = 48;
  const ARIA_LIVE_DEBOUNCE_MS = 400;
  const COALESCE_WINDOW_MS = 5 * 60 * 1000;

  function sendIpc(payload) {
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
    if (typeof url !== "string" || url.length === 0 || url.length > 2048) {
      return false;
    }
    return url.startsWith("https://") || url.startsWith("http://");
  }

  function isSafeAvatarUri(uri) {
    if (typeof uri !== "string") {
      return false;
    }
    return uri.startsWith("data:image/svg+xml;");
  }

  /**
   * Renders a list of semantic TextSpan objects into safe DOM nodes.
   * Expected span shape:
   *   { text: string, bold?: bool, italic?: bool, underline?: bool,
   *     strikethrough?: bool, monospace?: bool, fg?: "#rrggbb",
   *     bg?: "#rrggbb", url?: string }
   */
  function renderTextSpans(container, spans) {
    if (!Array.isArray(spans)) {
      return;
    }
    for (let i = 0; i < spans.length; i += 1) {
      const span = spans[i];
      if (!span || typeof span.text !== "string") {
        continue;
      }

      let node;
      if (span.url && isSafeExternalUrl(span.url)) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "zirc-link";
        btn.setAttribute("data-url", span.url);
        btn.appendChild(document.createTextNode(span.text));
        btn.addEventListener("click", function () {
          sendIpc({ type: "OpenExternalUrl", url: span.url });
        });
        node = btn;
      } else {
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
    row.setAttribute("aria-label", "Reakcje");

    if (!Array.isArray(reactions)) {
      return row;
    }

    for (let i = 0; i < reactions.length; i += 1) {
      const reaction = reactions[i];
      if (!reaction || typeof reaction.emoji !== "string") {
        continue;
      }
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "zirc-reaction-pill";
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
      this.maxNodes =
        typeof options.maxNodes === "number" && options.maxNodes >= 50
          ? options.maxNodes
          : DEFAULT_MAX_DOM_MESSAGES;

      this.pendingNewCount = 0;
      this.liveQueue = [];
      this.liveTimer = null;
      this.lastMsgMeta = null;

      this.bindEvents();
    }

    bindEvents() {
      if (this.scroller) {
        this.scroller.addEventListener("scroll", () => {
          if (this.isNearBottom()) {
            this.resetJumpButton();
          }
        });
      }
      if (this.jumpButton) {
        this.jumpButton.addEventListener("click", () => {
          this.scrollToBottom();
          this.resetJumpButton();
        });
      }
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

    scrollToBottom() {
      if (!this.scroller) {
        return;
      }
      this.scroller.scrollTop = this.scroller.scrollHeight;
    }

    updateJumpButton() {
      if (!this.jumpButton) {
        return;
      }
      if (this.pendingNewCount > 0) {
        this.jumpButton.hidden = false;
        this.jumpButton.textContent =
          "\u2193 Wr\u00f3\u0107 na d\u00f3\u0142 \u00b7 " +
          String(this.pendingNewCount) +
          " nowych";
      } else {
        this.jumpButton.hidden = true;
      }
    }

    resetJumpButton() {
      this.pendingNewCount = 0;
      this.updateJumpButton();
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
          this.liveRegion.textContent =
            String(batch.length) + " nowych wiadomo\u015bci";
        }
      }, ARIA_LIVE_DEBOUNCE_MS);
    }

    shouldCoalesce(msg) {
      if (!this.lastMsgMeta || msg.replyTo) {
        return false;
      }
      return (
        this.lastMsgMeta.author === msg.author &&
        typeof msg.timestampMs === "number" &&
        typeof this.lastMsgMeta.timestampMs === "number" &&
        msg.timestampMs - this.lastMsgMeta.timestampMs <= COALESCE_WINDOW_MS
      );
    }

    buildMessageElement(msg, coalesced) {
      const article = document.createElement("article");
      article.className = coalesced
        ? "zirc-message zirc-message--coalesced"
        : "zirc-message";
      if (msg.id) {
        article.setAttribute("data-msg-id", String(msg.id));
      }

      if (msg.replyTo) {
        const reply = document.createElement("div");
        reply.className = "zirc-reply-connector";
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

      if (coalesced) {
        const spacer = document.createElement("div");
        spacer.className = "zirc-avatar-spacer";
        spacer.setAttribute("aria-hidden", "true");
        row.appendChild(spacer);
      } else {
        row.appendChild(createAvatarElement(msg.author, msg.avatarDataUri));
      }

      const body = document.createElement("div");
      body.className = "zirc-message-body";

      if (!coalesced) {
        const header = document.createElement("header");
        header.className = "zirc-message-header";

        const author = document.createElement("span");
        author.className = "zirc-author";
        author.appendChild(document.createTextNode(String(msg.author || "")));
        header.appendChild(author);

        if (msg.timeLabel) {
          const time = document.createElement("time");
          time.className = "zirc-timestamp";
          time.appendChild(document.createTextNode(String(msg.timeLabel)));
          header.appendChild(time);
        }

        body.appendChild(header);
      }

      const content = document.createElement("div");
      content.className = "zirc-message-content";
      if (Array.isArray(msg.spans)) {
        renderTextSpans(content, msg.spans);
      } else if (typeof msg.text === "string") {
        content.appendChild(document.createTextNode(msg.text));
      }
      body.appendChild(content);

      if (Array.isArray(msg.reactions) && msg.reactions.length > 0) {
        body.appendChild(createReactionsRow(msg.reactions, msg.id));
      }

      row.appendChild(body);
      article.appendChild(row);
      return article;
    }

    trimOverflowFromTop() {
      const messages = this.list.querySelectorAll(".zirc-message");
      let excess = messages.length - this.maxNodes;
      while (excess > 0 && this.list.firstChild) {
        const first = this.list.firstChild;
        if (first.classList && first.classList.contains("zirc-message")) {
          excess -= 1;
        }
        this.list.removeChild(first);
      }
    }

    trimOverflowFromBottom() {
      const messages = this.list.querySelectorAll(".zirc-message");
      let excess = messages.length - this.maxNodes;
      while (excess > 0 && this.list.lastChild) {
        const last = this.list.lastChild;
        if (last.classList && last.classList.contains("zirc-message")) {
          excess -= 1;
        }
        this.list.removeChild(last);
      }
    }

    appendMessage(msg) {
      if (!this.list || !msg) {
        return;
      }
      const stickToBottom = this.isNearBottom();

      if (msg.dateSeparator) {
        this.list.appendChild(
          createSeparator("zirc-separator--date", String(msg.dateSeparator))
        );
      }
      if (msg.unreadSeparator) {
        this.list.appendChild(
          createSeparator("zirc-separator--unread", "Nowe wiadomo\u015bci")
        );
      }

      const coalesced = this.shouldCoalesce(msg);
      const el = this.buildMessageElement(msg, coalesced);
      this.list.appendChild(el);
      this.trimOverflowFromTop();

      this.lastMsgMeta = {
        author: msg.author,
        timestampMs: msg.timestampMs,
      };

      if (stickToBottom) {
        this.scrollToBottom();
      } else {
        this.pendingNewCount += 1;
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
      const prevHeight = this.scroller ? this.scroller.scrollHeight : 0;
      const prevTop = this.scroller ? this.scroller.scrollTop : 0;

      const fragment = document.createDocumentFragment();
      for (let i = 0; i < messages.length; i += 1) {
        fragment.appendChild(this.buildMessageElement(messages[i], false));
      }

      this.list.insertBefore(fragment, this.list.firstChild);
      this.trimOverflowFromBottom();

      if (this.scroller) {
        const heightDelta = this.scroller.scrollHeight - prevHeight;
        this.scroller.scrollTop = prevTop + heightDelta;
      }
    }

    setTypingUsers(nicks) {
      if (!this.typingBar) {
        return;
      }
      if (!Array.isArray(nicks) || nicks.length === 0) {
        this.typingBar.textContent = "";
        this.typingBar.hidden = true;
        return;
      }
      this.typingBar.hidden = false;
      if (nicks.length === 1) {
        this.typingBar.textContent = String(nicks[0]) + " pisze\u2026";
      } else if (nicks.length === 2) {
        this.typingBar.textContent =
          String(nicks[0]) + " i " + String(nicks[1]) + " pisz\u0105\u2026";
      } else {
        this.typingBar.textContent =
          String(nicks.length) + " os\u00f3b pisze\u2026";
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
    AUTOSCROLL_THRESHOLD_PX: AUTOSCROLL_THRESHOLD_PX,
    ARIA_LIVE_DEBOUNCE_MS: ARIA_LIVE_DEBOUNCE_MS,
  };
})();
