"use strict";

/**
 * zirc Layout Controller (Zones 1, 2, and 4)
 * Pure ES2020+ DOM management with strict XSS safety (textContent only).
 */
(() => {

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }
  const NARROW_BREAKPOINT = 900;
  const CONTEXT_DRAWER_BREAKPOINT = 1280;
  // Mirrors engine.rs STATUS_CHANNEL_ID_BASE (2^48, below Number.MAX_SAFE_INTEGER).
  const STATUS_CHANNEL_ID_BASE = 281474976710656;

  const SIDEBAR_WIDTH_MIN = 220;
  const SIDEBAR_WIDTH_MAX = 280;
  const SIDEBAR_WIDTH_DEFAULT = 248;
  const CONTEXT_WIDTH_MIN = 240;
  const CONTEXT_WIDTH_MAX = 320;
  const CONTEXT_WIDTH_DEFAULT = 264;
  const RESIZER_KEY_STEP = 8;
  const LAYOUT_EMIT_DEBOUNCE_MS = 250;
  const SECTION_ORDER = ["favorites", "channels", "dms"];
  const SECTION_LIST_IDS = {
    favorites: "list-favorites",
    channels: "list-channels",
    dms: "list-dms",
  };
  const SECTION_COUNT_IDS = {
    favorites: "count-favorites",
    channels: "count-channels",
    dms: "count-dms",
  };

  const STATUS_META = {
    connected: { key: "status.connected", cls: "is-connected" },
    connecting: { key: "status.connecting", cls: "is-connecting" },
    reconnecting: { key: "status.reconnecting", cls: "is-connecting" },
    disconnected: { key: "status.disconnected", cls: "is-disconnected" },
    error: { key: "status.error", cls: "is-error" },
  };

  function statusLabel(meta) {
    return t(meta && meta.key ? meta.key : "status.disconnected");
  }


  const MEMBERS_PAGE_SIZE = 200;
  const SEARCH_DEBOUNCE_MS = 250;
  const SEARCH_SCOPES = ["channel", "server", "all"];
  const SVG_NS = "http:" + "//www.w3.org/2000/svg";
  // i18n: TASK-10.01 (role labels and their textual descriptions)
  const RANK_GROUPS = [
    { key: "owner", prefix: "~", iconPath: "M3 18h18l-1-11l-5 4l-3-7l-3 7l-5-4z" },
    { key: "admin", prefix: "&", iconPath: "M12 3l7 3v5c0 5-3 8-7 10c-4-2-7-5-7-10v-5z" },
    { key: "op", prefix: "@", iconPath: "M12 3l9 9l-9 9l-9-9z" },
    { key: "halfop", prefix: "%", iconPath: "M12 3l9 9l-9 9z" },
    { key: "voice", prefix: "+", iconPath: "M12 4l8 14H4z" },
    { key: "regular", prefix: "", iconPath: "M12 9a3 3 0 1 0 0 6a3 3 0 1 0 0-6" },
  ];

  function groupLabel(group) {
    return t("layout.members.group." + group.key + ".label");
  }

  function groupRole(group) {
    return t("layout.members.group." + group.key + ".role");
  }


  const RANK_LEVELS = {
    owner: 5,
    admin: 4,
    op: 3,
    halfop: 2,
    voice: 1,
    regular: 0,
  };

  const state = {
    servers: [],
    activeServerId: null,
    activeChannelId: null,
    sidebarCollapsed: false,
    contextCollapsed: false,
    sidebarWidth: SIDEBAR_WIDTH_DEFAULT,
    contextWidth: CONTEXT_WIDTH_DEFAULT,
    activeTab: "members",
    filterText: "",
    membersFilter: "",
    membersVisibleLimit: MEMBERS_PAGE_SIZE,
    selfNick: "",
    selfPrefix: "",
    selfAway: false,
    dnd: false,
    collapsedSections: [],
    railOrder: [],
    members: [],
    searchResults: [],
    searchScope: "channel",
    searchQuery: "",
    lastSearchTerm: "",
    thread: null,
    threadFocusReturn: null,
  };

  const els = {};
  let activeMode = "desktop";
  let lastSidebarTrigger = null;
  let lastContextTrigger = null;
  let activeDrag = null;
  let layoutEmitTimer = null;
  let activeChannelMenuTrigger = null;
  let activeMemberMenuTrigger = null;
  let searchDebounceTimer = null;
  let lastTrapShift = false;

  function emit(type, payload = {}) {
    const detail = { type, payload };
    document.dispatchEvent(new CustomEvent("zirc:bridge-out", { detail }));
    if (typeof window.zircBridgeSend === "function") {
      window.zircBridgeSend(detail);
    }
  }

  function announce(message) {
    if (!els.announcer) return;
    els.announcer.textContent = "";
    requestAnimationFrame(() => {
      els.announcer.textContent = message;
    });
  }

  function el(tag, className, attrs = {}) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    for (const [k, v] of Object.entries(attrs)) {
      if (v === null || v === undefined || v === false) continue;
      node.setAttribute(k, v === true ? "" : String(v));
    }
    return node;
  }

  function appendIcon(parent, name, size) {
    const icons = window.zircIcons;
    if (!icons || typeof icons.icon !== "function") return null;
    const node = icons.icon(name, size);
    parent.appendChild(node);
    return node;
  }

  function isNarrow() {
    return window.innerWidth < NARROW_BREAKPOINT;
  }

  function monogram(name) {
    const trimmed = String(name || "?").trim();
    if (!trimmed) return "?";
    const parts = trimmed.split(/[\s._-]+/).filter(Boolean);
    if (parts.length >= 2) {
      return (parts[0][0] + parts[1][0]).toUpperCase();
    }
    return trimmed.slice(0, 2).toUpperCase();
  }

  const HEX_COLOR_RE = /^#[0-9a-fA-F]{6}$/;

  function validHexColor(value) {
    return typeof value === "string" && HEX_COLOR_RE.test(value) ? value : null;
  }

  function serverTlsEnabled(srv) {
    if (typeof srv.tlsEnabled === "boolean") return srv.tlsEnabled;
    if (typeof srv.tls_enabled === "boolean") return srv.tls_enabled;
    return srv.tls === true;
  }

  function serverRttMs(srv) {
    const raw = srv.rttMs !== undefined ? srv.rttMs : srv.rtt_ms;
    if (raw === null || raw === undefined) return null;
    const value = typeof raw === "number" ? raw : Number(raw);
    if (!Number.isFinite(value) || value < 0) return null;
    return Math.round(value);
  }

  function serverLabel(srv, meta) {
    const parts = [srv.name || srv.id, t("layout.server.status", { status: statusLabel(meta) })];
    const rtt = serverRttMs(srv);
    if (rtt !== null) parts.push(t("layout.server.rtt", { ms: rtt }));
    parts.push(serverTlsEnabled(srv) ? t("layout.server.tls") : t("layout.server.no_tls"));
    if (srv.mentions > 0) parts.push(t("layout.server.mentions", { count: srv.mentions }));
    else if (srv.unread > 0) parts.push(t("layout.server.unread", { count: srv.unread }));
    return parts.join(", ");
  }

  function connectionStatusLabel(srv, meta) {
    const parts = [t("status.connection_base", { status: statusLabel(meta) })];
    if (srv) {
      const attempt = Number(srv.reconnectAttempt);
      if (srv.status === "reconnecting" && Number.isFinite(attempt) && attempt > 0) {
        parts.push(t("status.attempt", { count: Math.floor(attempt) }));
      }
      const rtt = serverRttMs(srv);
      if (rtt !== null) parts.push(t("layout.server.rtt", { ms: rtt }));
      parts.push(serverTlsEnabled(srv) ? t("layout.server.tls") : t("layout.server.no_tls"));
    }
    return parts.join(", ");
  }

  function activeServer() {
    return state.servers.find((s) => s.id === state.activeServerId) || null;
  }

  function invokeServerCommand(commandName, fallbackType, serverId) {
    const commands = window.zircCommands;
    const fn =
      commands && typeof commands[commandName] === "function"
        ? commands[commandName]
        : null;
    if (fn) {
      fn(serverId);
      return;
    }
    emit(fallbackType, { server_id: serverId });
  }

  function serverMenuItems(srv) {
    const connected =
      srv.status === "connected" ||
      srv.status === "connecting" ||
      srv.status === "reconnecting";
    const canDisconnect = connected;
    const canConnect = !connected;
    // i18n: TASK-10.01
    return [
      {
        label: t("layout.server_menu.connect"),
        icon: "link",
        disabled: !canConnect,
        action: () => {
          invokeServerCommand("connectServer", "connect_server", srv.id);
        },
      },
      {
        label: t("layout.server_menu.disconnect"),
        icon: "leave",
        disabled: !canDisconnect,
        action: () => {
          invokeServerCommand("disconnectServer", "disconnect_server", srv.id);
        },
      },
      { separator: true },
      {
        label: t("layout.server_menu.edit"),
        icon: "edit",
        action: () => {
          emit("open_edit_server", { server_id: srv.id });
        },
      },
      {
        label: t("layout.server_menu.join"),
        icon: "plus",
        action: () => {
          emit("open_join_dialog", { server_id: srv.id });
        },
      },
      { separator: true },
      {
        label: t("layout.server_menu.mute"),
        icon: "mute",
        disabled: true,
        action: () => {},
      },
    ];
  }

  function openServerMenu(anchor, trigger) {
    const srv = activeServer();
    if (!srv) return false;
    const menu = window.zircContextMenu;
    if (!menu || typeof menu.open !== "function") return false;
    if (trigger && typeof trigger.focus === "function") {
      try {
        trigger.focus();
      } catch (_err) {
        // Focus is best-effort; the menu still opens.
      }
    }
    return menu.open(serverMenuItems(srv), anchor);
  }

  function serverMenuAnchor(element) {
    if (element && typeof element.getBoundingClientRect === "function") {
      return element.getBoundingClientRect();
    }
    return { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };
  }

  function handleServerMenuClick() {
    const menu = window.zircContextMenu;
    if (menu && typeof menu.isOpen === "function" && menu.isOpen()) {
      menu.close();
      return;
    }
    openServerMenu(serverMenuAnchor(els.btnServerMenu), els.btnServerMenu);
  }

  function handleServerHeaderContextMenu(event) {
    if (event && typeof event.preventDefault === "function") event.preventDefault();
    const x = event && typeof event.clientX === "number" ? event.clientX : NaN;
    const y = event && typeof event.clientY === "number" ? event.clientY : NaN;
    let anchor;
    if (Number.isFinite(x) && Number.isFinite(y)) {
      anchor = { left: x, top: y, right: x, bottom: y, width: 0, height: 0 };
    } else {
      anchor = serverMenuAnchor(els.sidebarHeader || els.btnServerMenu);
    }
    openServerMenu(anchor, els.btnServerMenu);
  }

  function activateServer(srv) {
    state.activeServerId = srv.id;
    renderServers();
    renderSidebar();
    updateSendAvailability();
    emit("select_server", { server_id: srv.id });
    announce(t("layout.announce.server_selected", { name: srv.name || srv.id }));
  }

  function serverRailKey(srv) {
    if (!srv || typeof srv !== "object") return "";
    if (typeof srv.profileId === "string" && srv.profileId.length > 0) return srv.profileId;
    if (typeof srv.profile_id === "string" && srv.profile_id.length > 0) return srv.profile_id;
    return String(srv.id === undefined || srv.id === null ? "" : srv.id);
  }

  function orderedServers() {
    if (!Array.isArray(state.railOrder) || state.railOrder.length === 0) {
      return state.servers.slice();
    }
    const rank = new Map();
    for (let i = 0; i < state.railOrder.length; i += 1) {
      const key = state.railOrder[i];
      if (typeof key === "string" && key.length > 0 && !rank.has(key)) rank.set(key, i);
    }
    const indexed = state.servers.map(function (srv, index) {
      return { srv: srv, index: index };
    });
    indexed.sort(function (a, b) {
      const ka = serverRailKey(a.srv);
      const kb = serverRailKey(b.srv);
      const ra = rank.has(ka) ? rank.get(ka) : Number.MAX_SAFE_INTEGER;
      const rb = rank.has(kb) ? rank.get(kb) : Number.MAX_SAFE_INTEGER;
      if (ra !== rb) return ra - rb;
      return a.index - b.index;
    });
    return indexed.map(function (entry) {
      return entry.srv;
    });
  }

  function selectServerIndex(index) {
    const parsed = typeof index === "number" ? index : Number(index);
    if (!Number.isInteger(parsed) || parsed < 1) return false;
    const srv = orderedServers()[parsed - 1];
    if (!srv) return false;
    activateServer(srv);
    return true;
  }

  function moveRailServer(serverKey, delta) {
    const ordered = orderedServers();
    if (ordered.length < 2) return false;
    const keys = ordered.map(serverRailKey);
    const fromIdx = keys.indexOf(serverKey);
    if (fromIdx < 0) return false;
    const toIdx = fromIdx + delta;
    if (toIdx < 0 || toIdx >= keys.length) return false;
    keys.splice(fromIdx, 1);
    keys.splice(toIdx, 0, serverKey);
    state.railOrder = keys;
    renderServers();
    emit("layout_changed", { rail_order: state.railOrder.slice() });
    return true;
  }

  function renderServers() {
    const list = els.serverList;
    if (!list) return;
    list.replaceChildren();

    for (const srv of orderedServers()) {
      const meta = STATUS_META[srv.status] || STATUS_META.disconnected;
      const isActive = srv.id === state.activeServerId;
      const label = serverLabel(srv, meta);
      const li = el("li", "zirc-rail-list-item", { role: "listitem" });

      const btn = el(
        "button",
        `zirc-rail-item${isActive ? " is-active" : ""}`,
        {
          type: "button",
          "aria-label": label,
          title: label,
          "aria-current": isActive ? "true" : "false",
          "data-server-id": srv.id,
          "data-status": srv.status || "disconnected",
        }
      );

      const mono = el("span", "zirc-rail-monogram", { "aria-hidden": "true" });
      const accent = validHexColor(
        srv.accentColor || srv.accent_color || srv.railColor || srv.rail_color
      );
      const accentFg = validHexColor(
        srv.accentFg || srv.accent_fg || srv.railColorFg || srv.rail_color_fg
      );
      if (accent) mono.style.setProperty("--rail-accent", accent);
      if (accentFg) mono.style.setProperty("--rail-accent-fg", accentFg);
      mono.textContent = monogram(srv.name || srv.id);
      btn.appendChild(mono);

      const dot = el("span", `zirc-rail-status ${meta.cls}`, {
        "aria-hidden": "true",
      });
      btn.appendChild(dot);

      if (srv.mentions > 0) {
        const badge = el("span", "zirc-badge zirc-rail-badge", { "aria-hidden": "true" });
        badge.textContent = srv.mentions > 99 ? "99+" : String(srv.mentions);
        btn.appendChild(badge);
      } else if (srv.unread > 0) {
        const dotUnread = el("span", "zirc-rail-activity", { "aria-hidden": "true" });
        btn.appendChild(dotUnread);
      }

      btn.addEventListener("click", () => activateServer(srv));
      btn.addEventListener("keydown", (event) => {
        if (!event.altKey || !event.shiftKey) return;
        const key = serverRailKey(srv);
        if (event.key === "ArrowUp") {
          if (moveRailServer(key, -1)) {
            event.preventDefault();
            const next = list.querySelector(`[data-server-id="${CSS.escape(srv.id)}"]`);
            if (next) next.focus();
          }
        } else if (event.key === "ArrowDown") {
          if (moveRailServer(key, 1)) {
            event.preventDefault();
            const next = list.querySelector(`[data-server-id="${CSS.escape(srv.id)}"]`);
            if (next) next.focus();
          }
        }
      });

      li.appendChild(btn);
      list.appendChild(li);
    }
  }

  function isStatusChannel(ch) {
    if (!ch || typeof ch !== "object") return false;
    if (ch.kind === "status" || ch.status === true) return true;
    const numericId = Number(ch.id);
    return Number.isFinite(numericId) && numericId >= STATUS_CHANNEL_ID_BASE;
  }

  function channelIsDm(ch) {
    return Boolean(ch && (ch.kind === "dm" || ch.is_direct === true || ch.isDirect === true));
  }

  function channelIsFavorite(ch) {
    return Boolean(ch && (ch.favorite === true || ch.is_favorite === true || ch.isFavorite === true));
  }

  function channelIsMuted(ch) {
    return Boolean(ch && (ch.muted === true || ch.is_muted === true || ch.isMuted === true));
  }

  function channelIsAway(ch) {
    return Boolean(ch && (ch.away === true || ch.is_away === true || ch.isAway === true));
  }

  function requestMarkChannelRead(ch) {
    const commands = window.zircCommands;
    if (commands && typeof commands.markChannelRead === "function") {
      commands.markChannelRead(state.activeServerId, ch.id);
      return;
    }
    emit("mark_read", {
      server_id: state.activeServerId,
      channel_id: ch.id,
      up_to: 0,
    });
  }

  function requestExportChannel(ch) {
    const commands = window.zircCommands;
    if (commands && typeof commands.exportChannel === "function") {
      const handled = commands.exportChannel(state.activeServerId, ch.id, "txt");
      if (handled !== false) return;
    }
    emit("export_channel", {
      server_id: state.activeServerId,
      channel_id: ch.id,
      format: "txt",
    });
  }

  function emitChannelPart(ch) {
    emit("part_channel", {
      server_id: state.activeServerId,
      channel_id: ch.id,
    });
  }

  function channelMenuItems(ch) {
    const isFavorite = channelIsFavorite(ch);
    const isMuted = channelIsMuted(ch);
    const isDm = channelIsDm(ch);
    // i18n: TASK-10.01
    return [
      {
        label: (isFavorite ? t("layout.channel_menu.unpin") : t("layout.channel_menu.pin")),
        icon: "pin",
        action: () => {
          emit("toggle_favorite", {
            server_id: state.activeServerId,
            channel_id: ch.id,
            favorite: !isFavorite,
          });
        },
      },
      {
        label: (isMuted ? t("layout.channel_menu.unmute") : t("layout.channel_menu.mute")),
        icon: "mute",
        action: () => {
          emit("toggle_mute", {
            server_id: state.activeServerId,
            channel_id: ch.id,
            muted: !isMuted,
          });
        },
      },
      {
        label: t("layout.channel_menu.mark_read"),
        icon: "check",
        action: () => requestMarkChannelRead(ch),
      },
      { separator: true },
      {
        label: (isDm ? t("layout.channel_menu.close_dm") : t("layout.channel_menu.part")),
        icon: "leave",
        danger: true,
        action: () => emitChannelPart(ch),
      },
      {
        label: t("layout.channel_menu.export"),
        icon: "external",
        action: () => requestExportChannel(ch),
      },
    ];
  }

  function eventMenuAnchor(event, fallbackElement) {
    const x = event && typeof event.clientX === "number" ? event.clientX : NaN;
    const y = event && typeof event.clientY === "number" ? event.clientY : NaN;
    if (Number.isFinite(x) && Number.isFinite(y)) {
      return { left: x, top: y, right: x, bottom: y, width: 0, height: 0 };
    }
    return serverMenuAnchor(fallbackElement);
  }

  function openChannelMenu(ch, anchor, trigger) {
    if (!ch || isStatusChannel(ch)) return false;
    const menu = window.zircContextMenu;
    if (!menu || typeof menu.open !== "function") return false;
    if (trigger && typeof trigger.focus === "function") {
      try {
        trigger.focus();
      } catch (_err) {
        // Focus is best-effort; the menu still opens.
      }
    }
    const opened = menu.open(channelMenuItems(ch), anchor);
    if (opened) activeChannelMenuTrigger = trigger || null;
    return opened;
  }

  function activateChannel(ch, displayName) {
    state.activeChannelId = ch.id;
    renderSidebar();
    updateSendAvailability();
    emit("select_channel", { server_id: state.activeServerId, channel_id: ch.id });
    announce(t("layout.announce.channel_opened", { name: displayName }));
    if (isNarrow()) {
      setSidebarCollapsed(true);
    }
  }

  function buildChannelItem(ch) {
    const li = el("li", "zirc-channel-list-item", { role: "listitem" });
    const isActive = ch.id === state.activeChannelId;
    const isStatus = isStatusChannel(ch);
    const isDm = channelIsDm(ch);
    const isAway = channelIsAway(ch);
    const isMuted = channelIsMuted(ch);
    const displayName = isStatus ? t("chat.status_buffer_title") : ch.name || ch.id;

    const labelParts = [displayName];
    if (!isStatus && isDm && isAway) labelParts.push(t("layout.channel.away"));
    if (ch.mentions > 0) labelParts.push(t("layout.channel.mentions", { count: ch.mentions }));
    else if (ch.unread > 0) labelParts.push(t("layout.channel.unread", { count: ch.unread }));
    if (isMuted) labelParts.push(t("layout.channel.muted"));

    const btn = el(
      "button",
      `zirc-channel-item${isStatus ? " is-status" : ""}${isActive ? " is-active" : ""}${ch.unread > 0 ? " is-unread" : ""}${ch.mentions > 0 ? " is-mention" : ""}`,
      {
        type: "button",
        "aria-label": labelParts.join(", "),
        "aria-current": isActive ? "true" : "false",
        "aria-haspopup": isStatus ? null : "menu",
        "data-channel-id": ch.id,
        title: displayName,
      }
    );

    const prefix = el("span", "zirc-channel-prefix", { "aria-hidden": "true" });
    if (isStatus) {
      appendIcon(prefix, "settings", 16);
    } else if (isDm) {
      prefix.classList.add("is-dm");
      if (isAway) prefix.classList.add("is-away");
      appendIcon(prefix, "dot", 16);
    } else {
      const rawName = String(ch.name || "");
      prefix.textContent = rawName.startsWith("&") ? "&" : "#";
    }
    btn.appendChild(prefix);

    const name = el("span", "zirc-channel-name", { title: displayName });
    name.textContent = displayName;
    btn.appendChild(name);

    if (isMuted) {
      const mute = el("span", "zirc-channel-mute", {
        "aria-hidden": "true",
        title: t("layout.channel.muted_title"),
      });
      appendIcon(mute, "mute", 16);
      btn.appendChild(mute);
    }

    if (ch.mentions > 0) {
      const badge = el("span", "zirc-badge is-mention", { "aria-hidden": "true" });
      badge.textContent = ch.mentions > 99 ? "99+" : String(ch.mentions);
      btn.appendChild(badge);
    } else if (ch.unread > 0) {
      const badge = el("span", "zirc-badge is-unread", { "aria-hidden": "true" });
      badge.textContent = ch.unread > 99 ? "99+" : String(ch.unread);
      btn.appendChild(badge);
    }

    btn.addEventListener("click", () => activateChannel(ch, displayName));
    btn.addEventListener("keydown", (event) => {
      if (!event) return;
      const key = event.key;
      if (key === "ContextMenu" || (key === "F10" && event.shiftKey)) {
        if (isStatus) return;
        if (typeof event.preventDefault === "function") event.preventDefault();
        if (typeof event.stopPropagation === "function") event.stopPropagation();
        openChannelMenu(ch, serverMenuAnchor(btn), btn);
        return;
      }
      if (key === "Delete" && !isStatus) {
        if (typeof event.preventDefault === "function") event.preventDefault();
        if (typeof event.stopPropagation === "function") event.stopPropagation();
        emitChannelPart(ch);
        return;
      }
      if (
        key === "Enter" &&
        !event.shiftKey &&
        !event.ctrlKey &&
        !event.metaKey &&
        !event.altKey
      ) {
        if (typeof event.preventDefault === "function") event.preventDefault();
        activateChannel(ch, displayName);
      }
    });

    li.appendChild(btn);

    if (!isStatus) {
      const nameText = ch.name || ch.id;
      const actions = el("div", "zirc-channel-actions");
      const isFavorite = channelIsFavorite(ch);

      const pinLabel = isFavorite
        ? t("layout.channel.unpin", { name: nameText })
        : t("layout.channel.pin", { name: nameText });
      const pinBtn = el("button", "zirc-channel-action", {
        type: "button",
        "aria-label": pinLabel,
        title: pinLabel,
      });
      appendIcon(pinBtn, "pin", 16);
      pinBtn.addEventListener("click", (event) => {
        event.stopPropagation();
        emit("toggle_favorite", {
          server_id: state.activeServerId,
          channel_id: ch.id,
          favorite: !isFavorite,
        });
      });
      actions.appendChild(pinBtn);

      const leaveLabel = isDm
        ? t("layout.channel.close_dm", { name: nameText })
        : t("layout.channel.part", { name: nameText });
      const leaveBtn = el("button", "zirc-channel-action zirc-channel-leave", {
        type: "button",
        "aria-label": leaveLabel,
        title: leaveLabel,
      });
      appendIcon(leaveBtn, "leave", 16);
      leaveBtn.addEventListener("click", (event) => {
        event.stopPropagation();
        emitChannelPart(ch);
      });
      actions.appendChild(leaveBtn);

      const menuLabel = t("layout.channel.menu", { name: nameText });
      const menuBtn = el("button", "zirc-channel-action zirc-channel-menu-btn", {
        type: "button",
        "aria-label": menuLabel,
        title: menuLabel,
        "aria-haspopup": "menu",
        "aria-expanded": "false",
      });
      menuBtn.textContent = "⋯";
      menuBtn.addEventListener("click", (event) => {
        event.stopPropagation();
        const menu = window.zircContextMenu;
        if (
          menu &&
          typeof menu.isOpen === "function" &&
          menu.isOpen() &&
          activeChannelMenuTrigger === menuBtn
        ) {
          menu.close();
          activeChannelMenuTrigger = null;
          return;
        }
        openChannelMenu(ch, serverMenuAnchor(menuBtn), menuBtn);
      });
      actions.appendChild(menuBtn);

      li.appendChild(actions);
      li.addEventListener("contextmenu", (event) => {
        if (event && typeof event.preventDefault === "function") event.preventDefault();
        openChannelMenu(ch, eventMenuAnchor(event, btn), btn);
      });
    }

    return li;
  }

  function sectionKeyForToggle(toggle) {
    if (!toggle) return null;
    if (typeof toggle.closest === "function") {
      const section = toggle.closest(".zirc-section");
      if (section && typeof section.getAttribute === "function") {
        const key = section.getAttribute("data-section");
        if (SECTION_ORDER.indexOf(key) >= 0) return key;
      }
    }
    const targetId =
      typeof toggle.getAttribute === "function" ? toggle.getAttribute("aria-controls") : "";
    for (const key of SECTION_ORDER) {
      if (SECTION_LIST_IDS[key] === targetId) return key;
    }
    return null;
  }

  function isSectionCollapsed(key) {
    return state.collapsedSections.indexOf(key) >= 0;
  }

  function normalizeCollapsedSections(value) {
    if (!Array.isArray(value)) return [];
    return SECTION_ORDER.filter((key) => value.indexOf(key) >= 0);
  }

  function sectionListFor(key) {
    if (key === "favorites") return els.listFavorites;
    if (key === "channels") return els.listChannels;
    if (key === "dms") return els.listDms;
    return null;
  }

  function sectionToggleFor(key) {
    if (els.sectionToggles && els.sectionToggles[key]) return els.sectionToggles[key];
    if (typeof document.querySelector !== "function") return null;
    try {
      return document.querySelector(`.zirc-section[data-section="${key}"] .zirc-section-toggle`);
    } catch (_err) {
      return null;
    }
  }

  function sectionCountFor(key) {
    if (els.sectionCounts && els.sectionCounts[key]) return els.sectionCounts[key];
    const id = SECTION_COUNT_IDS[key];
    return id ? document.getElementById(id) : null;
  }

  function syncSectionState() {
    for (const key of SECTION_ORDER) {
      const collapsed = isSectionCollapsed(key);
      const toggle = sectionToggleFor(key);
      if (toggle) toggle.setAttribute("aria-expanded", collapsed ? "false" : "true");
      const list = sectionListFor(key);
      if (list) list.hidden = collapsed;
    }
  }

  function toggleSection(key) {
    if (!key || SECTION_ORDER.indexOf(key) < 0) return;
    if (isSectionCollapsed(key)) {
      state.collapsedSections = state.collapsedSections.filter((item) => item !== key);
    } else {
      state.collapsedSections = normalizeCollapsedSections(state.collapsedSections.concat(key));
    }
    syncSectionState();
    emitLayoutState();
  }

  function sectionTotals(items) {
    let unread = 0;
    let mentions = 0;
    for (const ch of items) {
      const unreadCount = Number(ch.unread);
      const mentionCount = Number(ch.mentions);
      if (Number.isFinite(unreadCount) && unreadCount > 0) unread += unreadCount;
      if (Number.isFinite(mentionCount) && mentionCount > 0) mentions += mentionCount;
    }
    return { unread, mentions };
  }

  function renderSectionCount(key, items) {
    const node = sectionCountFor(key);
    if (!node) return;
    const totals = sectionTotals(items);
    const count = totals.mentions > 0 ? totals.mentions : totals.unread;
    if (count > 0) {
      node.textContent = count > 99 ? "99+" : String(count);
      node.hidden = false;
      node.classList.toggle("is-mention", totals.mentions > 0);
      node.classList.toggle("is-unread", totals.mentions === 0 && totals.unread > 0);
      node.setAttribute(
        "title",
        totals.mentions > 0
          ? t("layout.section.mentions", { count: totals.mentions })
          : t("layout.section.unread", { count: totals.unread })
      );
    } else {
      node.hidden = true;
      node.textContent = "";
      node.classList.remove("is-mention", "is-unread");
      node.removeAttribute("title");
    }
  }

  function renderSidebar() {
    const active = state.servers.find((s) => s.id === state.activeServerId);
    if (els.serverName) {
      els.serverName.textContent = active ? active.name : "zirc";
    }
    if (els.connectionStatus) {
      const meta = STATUS_META[active?.status] || STATUS_META.disconnected;
      const statusLabel = connectionStatusLabel(active, meta);
      els.connectionStatus.replaceChildren();
      els.connectionStatus.className = `zirc-status-badge ${meta.cls}`;
      els.connectionStatus.setAttribute("aria-label", statusLabel);
      els.connectionStatus.title = statusLabel;
    }
    if (els.btnServerMenu) {
      if (active) {
        els.btnServerMenu.removeAttribute("aria-disabled");
      } else {
        els.btnServerMenu.setAttribute("aria-disabled", "true");
      }
    }

    const q = state.filterText.trim().toLowerCase();
    const channels = active?.channels || [];
    // The server status entry is always visible and never filtered or partable.
    const statusEntries = channels.filter((c) => isStatusChannel(c));
    const nonStatus = channels.filter((c) => !isStatusChannel(c));
    const favoritesAll = nonStatus.filter((c) => channelIsFavorite(c));
    const regularAll = nonStatus.filter((c) => !channelIsFavorite(c) && !channelIsDm(c));
    const dmsAll = nonStatus.filter((c) => !channelIsFavorite(c) && channelIsDm(c));
    const matchesFilter = (c) =>
      !q || String(c.name || "").toLowerCase().includes(q);
    const favorites = q ? favoritesAll.filter(matchesFilter) : favoritesAll;
    const regular = q ? regularAll.filter(matchesFilter) : regularAll;
    const dms = q ? dmsAll.filter(matchesFilter) : dmsAll;

    renderSectionCount("favorites", favoritesAll);
    renderSectionCount("channels", regularAll);
    renderSectionCount("dms", dmsAll);
    syncSectionState();

    const populate = (ul, items, emptyLabel, trailingHint) => {
      if (!ul) return;
      ul.replaceChildren();
      if (items.length === 0) {
        const hint = el("li", "zirc-sidebar-empty", { role: "listitem" });
        hint.textContent = emptyLabel;
        ul.appendChild(hint);
        return;
      }
      for (const ch of items) ul.appendChild(buildChannelItem(ch));
      if (trailingHint) {
        const hint = el("li", "zirc-sidebar-empty", { role: "listitem" });
        hint.textContent = trailingHint;
        ul.appendChild(hint);
      }
    };

    const noResults = t("sidebar.empty.no_results");
    populate(
      els.listFavorites,
      favorites,
      q ? noResults : t("sidebar.empty.favorites")
    );
    const channelItems = statusEntries.concat(regular);
    const channelTrailing =
      q && regular.length === 0 && statusEntries.length > 0 ? noResults : "";
    populate(
      els.listChannels,
      channelItems,
      q ? noResults : t("sidebar.empty.channels"),
      channelTrailing
    );
    populate(
      els.listDms,
      dms,
      q ? noResults : t("sidebar.empty.dms")
    );
  }

  function normalizeFilterText(value) {
    let text = String(value || "").toLocaleLowerCase();
    text = text.replace(/ł/g, "l");
    if (typeof text.normalize === "function") {
      text = text.normalize("NFD").replace(/[\u0300-\u036f]/g, "");
    }
    return text;
  }

  function rankGroupForKey(key) {
    for (const group of RANK_GROUPS) {
      if (group.key === key) return group;
    }
    return RANK_GROUPS[RANK_GROUPS.length - 1];
  }

  function memberGroupKey(member) {
    if (!member || typeof member !== "object") return "regular";
    const raw =
      member.highest_prefix !== undefined
        ? member.highest_prefix
        : member.rank !== undefined
          ? member.rank
          : member.prefix;
    if (typeof raw !== "string") return "regular";
    const trimmed = raw.trim();
    if (!trimmed) return "regular";
    const first = trimmed.charAt(0);
    if (first === "~") return "owner";
    if (first === "&") return "admin";
    if (first === "@") return "op";
    if (first === "%") return "halfop";
    if (first === "+") return "voice";
    const lower = trimmed.toLowerCase();
    if (
      lower === "owner" ||
      lower === "admin" ||
      lower === "op" ||
      lower === "halfop" ||
      lower === "voice"
    ) {
      return lower;
    }
    return "regular";
  }

  function memberPrefix(member) {
    return rankGroupForKey(memberGroupKey(member)).prefix;
  }

  function selfMember() {
    if (!state.selfNick) return null;
    const wanted = normalizeFilterText(state.selfNick);
    for (const member of state.members) {
      if (!member || typeof member.nick !== "string") continue;
      if (normalizeFilterText(member.nick) === wanted) return member;
    }
    return null;
  }

  function selfRankLevel() {
    const self = selfMember();
    let prefix = "";
    if (self) {
      prefix = memberPrefix(self);
    } else if (state.selfPrefix) {
      prefix = state.selfPrefix;
    }
    if (prefix === "~") return RANK_LEVELS.owner;
    if (prefix === "&") return RANK_LEVELS.admin;
    if (prefix === "@") return RANK_LEVELS.op;
    if (prefix === "%") return RANK_LEVELS.halfop;
    if (prefix === "+") return RANK_LEVELS.voice;
    return RANK_LEVELS.regular;
  }

  function activeChannelContext() {
    const server = state.servers.find((srv) => srv.id === state.activeServerId);
    if (!server || !Array.isArray(server.channels)) return null;
    const channel = server.channels.find((ch) => ch.id === state.activeChannelId);
    if (!channel || isStatusChannel(channel) || channelIsDm(channel)) return null;
    const name = typeof channel.name === "string" ? channel.name.trim() : "";
    return name ? { id: channel.id, name } : null;
  }

  function sendSlashCommand(command) {
    if (!state.activeServerId) return false;
    emit("send_message", {
      text: command,
      server_id: state.activeServerId,
      channel_id: state.activeChannelId,
    });
    return true;
  }

  function insertMention(nick) {
    const clean = String(nick || "").replace(/^[@+%~&]+/, "").trim();
    if (!clean) return;
    const composer = window.zircComposer;
    if (composer && typeof composer.insertMention === "function") {
      if (composer.insertMention(clean) !== false) return;
    }
    const input = document.getElementById("composer-input");
    if (!input) return;
    const token = `@${clean} `;
    const start =
      typeof input.selectionStart === "number" ? input.selectionStart : input.value.length;
    const end = typeof input.selectionEnd === "number" ? input.selectionEnd : start;
    const before = input.value.slice(0, start);
    const after = input.value.slice(end);
    const spacer = before.length > 0 && !/\s$/.test(before) ? " " : "";
    input.value = `${before}${spacer}${token}${after}`;
    const caret = before.length + spacer.length + token.length;
    if (typeof input.setSelectionRange === "function") {
      input.setSelectionRange(caret, caret);
    }
    input.dispatchEvent(new Event("input", { bubbles: true }));
    if (typeof input.focus === "function") input.focus();
  }

  function memberMenuItems(member) {
    const key = memberGroupKey(member);
    const group = rankGroupForKey(key);
    const nick = member.nick;
    const selfKey = normalizeFilterText(state.selfNick);
    const isSelf = Boolean(selfKey && normalizeFilterText(nick) === selfKey);
    const channel = activeChannelContext();
    const ownLevel = selfRankLevel();
    const targetLevel = RANK_LEVELS[key] || 0;
    const canModerate = Boolean(channel) && ownLevel >= RANK_LEVELS.op && ownLevel > targetLevel;
    const canOp = canModerate;
    const canVoice =
      Boolean(channel) &&
      ownLevel >= RANK_LEVELS.halfop &&
      ownLevel > targetLevel &&
      !isSelf;

    const targetPrefix = group.prefix;
    const hasOp = targetPrefix === "@" || targetPrefix === "&" || targetPrefix === "~";
    const hasVoice = hasOp || targetPrefix === "+";

    const items = [
      {
        label: t("layout.member_menu.dm"),
        icon: "send",
        action: () => {
          emit("open_dm", { server_id: state.activeServerId, nick });
        },
      },
      {
        label: t("layout.member_menu.mention"),
        icon: "users",
        action: () => insertMention(nick),
      },
      {
        label: t("layout.member_menu.whois"),
        icon: "info",
        action: () => {
          sendSlashCommand(`/whois ${nick}`);
        },
      },
      {
        label: t("layout.member_menu.ignore"),
        icon: "mute",
        action: () => {
          sendSlashCommand(`/ignore ${nick}`);
        },
      },
    ];

    if (!isSelf) {
      items.push({ separator: true });
      items.push({
        label: t("layout.member_menu.kick"),
        icon: "leave",
        danger: true,
        disabled: !canModerate,
        action: () => {
          if (!channel) return;
          sendSlashCommand(`/kick ${nick} ${t("layout.member_menu.kick_reason")}`);
        },
      });
      items.push({
        label: t("layout.member_menu.ban"),
        icon: "trash",
        danger: true,
        disabled: !canModerate,
        action: () => {
          sendSlashCommand(`/ban ${nick}`);
        },
      });
      items.push({ separator: true });
      items.push({
        label: hasOp ? t("layout.member_menu.deop") : t("layout.member_menu.op"),
        icon: "check",
        disabled: !canOp,
        action: () => {
          if (!channel) return;
          sendSlashCommand(`/mode ${channel.name} ${hasOp ? "-o" : "+o"} ${nick}`);
        },
      });
      items.push({
        label: hasVoice ? t("layout.member_menu.devoice") : t("layout.member_menu.voice"),
        icon: "plus",
        disabled: !canVoice,
        action: () => {
          if (!channel) return;
          sendSlashCommand(`/mode ${channel.name} ${hasVoice ? "-v" : "+v"} ${nick}`);
        },
      });
    }
    return items;
  }

  function openMemberMenu(member, anchor, trigger) {
    const menu = window.zircContextMenu;
    if (!menu || typeof menu.open !== "function") return false;
    if (trigger && typeof trigger.focus === "function") {
      try {
        trigger.focus();
      } catch (_err) {
        // Focus is best-effort; the menu still opens.
      }
    }
    const opened = menu.open(memberMenuItems(member), anchor);
    if (opened) activeMemberMenuTrigger = trigger || null;
    return opened;
  }

  function buildRankIcon(group) {
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("class", "zirc-icon zirc-icon--sm");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("width", "16");
    svg.setAttribute("height", "16");
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("focusable", "false");
    svg.setAttribute("data-rank", group.key);
    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", group.iconPath);
    path.setAttribute("fill", "none");
    path.setAttribute("stroke", "currentColor");
    path.setAttribute("stroke-width", "2");
    path.setAttribute("stroke-linecap", "round");
    path.setAttribute("stroke-linejoin", "round");
    svg.appendChild(path);
    return svg;
  }

  function renderMembers() {
    const container = els.membersGroups;
    if (!container) return;
    container.replaceChildren();

    const query = normalizeFilterText(state.membersFilter);
    const total = state.members.length;
    const buckets = {};
    for (const group of RANK_GROUPS) buckets[group.key] = [];

    for (const member of state.members) {
      if (!member || typeof member !== "object") continue;
      const nick = typeof member.nick === "string" ? member.nick : "";
      if (!nick) continue;
      if (query && normalizeFilterText(nick).indexOf(query) < 0) continue;
      const key = memberGroupKey(member);
      (buckets[key] || buckets.regular).push(member);
    }

    let visibleTotal = 0;
    for (const group of RANK_GROUPS) {
      visibleTotal += buckets[group.key].length;
    }

    if (els.membersCount) {
      els.membersCount.textContent = `${visibleTotal} / ${total}`;
      els.membersCount.setAttribute(
        "aria-label",
        t("layout.members.count_aria", { visible: visibleTotal, total: total })
      );
    }

    if (visibleTotal === 0) {
      const empty = el("p", "zirc-members-empty");
      empty.textContent = query
        ? t("layout.members.empty_filtered")
        : t("layout.members.empty");
      container.appendChild(empty);
      return;
    }

    const limit = Math.max(1, Number(state.membersVisibleLimit) || MEMBERS_PAGE_SIZE);
    const selfKey = normalizeFilterText(state.selfNick);
    let rendered = 0;

    for (const group of RANK_GROUPS) {
      const items = buckets[group.key];
      if (!items || items.length === 0) continue;
      if (rendered >= limit) break;

      const section = el("section", "zirc-member-group", {
        "aria-label": t("layout.members.group_aria", {
          label: groupLabel(group),
          role: groupRole(group),
        }),
      });
      const heading = el("h3", "zirc-member-group-title");
      const iconWrap = el("span", "zirc-member-group-icon", { "aria-hidden": "true" });
      iconWrap.appendChild(buildRankIcon(group));
      heading.appendChild(iconWrap);
      const label = el("span", "zirc-member-group-label");
      label.textContent = groupLabel(group);
      heading.appendChild(label);
      const role = el("span", "zirc-member-group-role");
      role.textContent = groupRole(group);
      heading.appendChild(role);
      const count = el("span", "zirc-member-group-count");
      count.textContent = String(items.length);
      heading.appendChild(count);
      section.appendChild(heading);

      const ul = el("ul", "zirc-member-list", { role: "list" });
      for (const member of items) {
        if (rendered >= limit) break;
        const nick = member.nick;
        const away = member.away === true || member.is_away === true;
        const isSelf = Boolean(selfKey && normalizeFilterText(nick) === selfKey);
        const prefix = group.prefix;
        const li = el(
          "li",
          `zirc-member-item${away ? " is-away" : ""}${isSelf ? " is-self" : ""}`,
          { role: "listitem" }
        );
        const ariaLabel = t("layout.members.member_aria", {
          prefix: prefix,
          nick: nick,
          role: groupRole(group),
          away: away ? t("layout.members.away") : "",
          self: isSelf ? t("layout.members.self") : "",
        });
        const btn = el("button", "zirc-member-btn", {
          type: "button",
          "aria-label": ariaLabel,
          title: nick,
        });

        const dot = el("span", `zirc-status-dot ${away ? "is-away" : "is-online"}`, {
          "aria-hidden": "true",
        });
        btn.appendChild(dot);

        const nickEl = el("span", "zirc-member-nick");
        nickEl.textContent = `${prefix}${nick}`;
        btn.appendChild(nickEl);

        btn.addEventListener("click", () => {
          emit("open_dm", { server_id: state.activeServerId, nick });
        });
        btn.addEventListener("keydown", (event) => {
          if (!event) return;
          const keyName = event.key;
          if (keyName === "ContextMenu" || (keyName === "F10" && event.shiftKey)) {
            if (typeof event.preventDefault === "function") event.preventDefault();
            if (typeof event.stopPropagation === "function") event.stopPropagation();
            openMemberMenu(member, serverMenuAnchor(btn), btn);
          }
        });
        li.appendChild(btn);

        const menuLabel = t("layout.members.menu", { nick: nick });
        const menuBtn = el("button", "zirc-member-action zirc-member-menu-btn", {
          type: "button",
          "aria-label": menuLabel,
          title: menuLabel,
          "aria-haspopup": "menu",
          "aria-expanded": "false",
        });
        menuBtn.textContent = "⋯";
        menuBtn.addEventListener("click", (event) => {
          event.stopPropagation();
          const menu = window.zircContextMenu;
          if (
            menu &&
            typeof menu.isOpen === "function" &&
            menu.isOpen() &&
            activeMemberMenuTrigger === menuBtn
          ) {
            menu.close();
            activeMemberMenuTrigger = null;
            return;
          }
          openMemberMenu(member, serverMenuAnchor(menuBtn), menuBtn);
        });
        li.appendChild(menuBtn);

        li.addEventListener("contextmenu", (event) => {
          if (event && typeof event.preventDefault === "function") event.preventDefault();
          openMemberMenu(member, eventMenuAnchor(event, btn), btn);
        });

        ul.appendChild(li);
        rendered += 1;
      }
      section.appendChild(ul);
      container.appendChild(section);
    }

    const remaining = visibleTotal - rendered;
    if (remaining > 0) {
      const more = el("button", "zirc-members-more", {
        type: "button",
        "aria-label": t("layout.members.more_aria", { count: remaining }),
      });
      more.textContent = t("layout.members.more", { count: remaining });
      more.addEventListener("click", () => {
        state.membersVisibleLimit =
          (Number(state.membersVisibleLimit) || MEMBERS_PAGE_SIZE) + MEMBERS_PAGE_SIZE;
        renderMembers();
      });
      container.appendChild(more);
    }
  }

  function normalizeSearchScope(value) {
    return SEARCH_SCOPES.indexOf(value) >= 0 ? value : "channel";
  }

  function utf8ByteLength(codePoint) {
    if (codePoint <= 0x7f) return 1;
    if (codePoint <= 0x7ff) return 2;
    if (codePoint <= 0xffff) return 3;
    return 4;
  }

  function byteOffsetToUtf16Index(text, byteOffset) {
    if (typeof byteOffset !== "number" || !Number.isFinite(byteOffset) || byteOffset <= 0) {
      return 0;
    }
    let bytes = 0;
    let index = 0;
    for (const ch of text) {
      if (bytes >= byteOffset) return index;
      const size = utf8ByteLength(ch.codePointAt(0));
      if (bytes + size > byteOffset) return index;
      bytes += size;
      index += ch.length;
    }
    return text.length;
  }

  function appendSearchSnippet(container, text, matchStart, matchEnd) {
    const safeText = typeof text === "string" ? text : "";
    const start = byteOffsetToUtf16Index(safeText, matchStart);
    const end = byteOffsetToUtf16Index(safeText, matchEnd);
    if (end <= start) {
      container.textContent = safeText;
      return;
    }
    if (start > 0) {
      container.appendChild(document.createTextNode(safeText.slice(0, start)));
    }
    const mark = el("mark", "zirc-search-highlight");
    mark.textContent = safeText.slice(start, end);
    container.appendChild(mark);
    if (end < safeText.length) {
      container.appendChild(document.createTextNode(safeText.slice(end)));
    }
  }

  function renderSearchResults() {
    const list = els.searchResults;
    if (!list) return;
    list.replaceChildren();

    if (state.searchResults.length === 0) {
      const term = typeof state.lastSearchTerm === "string" ? state.lastSearchTerm.trim() : "";
      if (term) {
        const empty = el("li", "zirc-search-empty", { role: "status" });
        empty.textContent = t("layout.search.empty", { term: term });
        list.appendChild(empty);
      }
      return;
    }

    for (const item of state.searchResults) {
      const li = el("li", "zirc-search-result-item", { role: "listitem" });
      const nickText = item.nick || "";
      const channelText = item.channelName || "";
      const showChannel = state.searchScope !== "channel" && channelText.length > 0;
      const jumpLabel = showChannel
        ? t("layout.search.jump_channel", { nick: nickText || "?", channel: channelText })
        : t("layout.search.jump", { nick: nickText || "?" });
      const btn = el("button", "zirc-search-result-btn", {
        type: "button",
        "aria-label": jumpLabel,
      });

      const meta = el("div", "zirc-search-result-meta");
      const identity = el("span", "zirc-search-result-identity");
      const nick = el("span", "zirc-search-result-nick");
      nick.textContent = nickText;
      identity.appendChild(nick);
      if (showChannel) {
        const channel = el("span", "zirc-search-result-channel");
        channel.textContent = channelText;
        identity.appendChild(channel);
      }
      const time = el("span", "zirc-search-result-time");
      time.textContent = item.time || "";
      meta.appendChild(identity);
      meta.appendChild(time);

      const text = el("div", "zirc-search-result-text");
      text.setAttribute("dir", "auto");
      const snippetStart =
        typeof item.snippetMatchStart === "number" ? item.snippetMatchStart : -1;
      const snippetEnd =
        typeof item.snippetMatchEnd === "number" ? item.snippetMatchEnd : -1;
      if (snippetStart >= 0 && snippetEnd > snippetStart) {
        appendSearchSnippet(text, item.text || "", snippetStart, snippetEnd);
      } else {
        text.textContent = item.text || "";
      }

      btn.appendChild(meta);
      btn.appendChild(text);
      btn.addEventListener("click", () => {
        if (!item.id) return;
        const payload = { message_id: item.id };
        if (item.serverId !== undefined && item.serverId !== null) {
          payload.server_id = item.serverId;
        }
        if (item.channelId !== undefined && item.channelId !== null) {
          payload.channel_id = item.channelId;
        }
        emit("jump_to_message", payload);
      });

      li.appendChild(btn);
      list.appendChild(li);
    }
  }

  function effectiveSearchQuery() {
    const base = els.searchInput ? els.searchInput.value.trim() : "";
    const parts = [];
    if (base) parts.push(base);
    const afterVal = els.searchAfterDate ? els.searchAfterDate.value.trim() : "";
    if (afterVal && !/\bafter:\S+/i.test(base)) {
      parts.push("after:" + afterVal);
    }
    const beforeVal = els.searchBeforeDate ? els.searchBeforeDate.value.trim() : "";
    if (beforeVal && !/\bbefore:\S+/i.test(base)) {
      parts.push("before:" + beforeVal);
    }
    return parts.join(" ");
  }

  function runSearch() {
    const query = effectiveSearchQuery();
    state.searchQuery = query;
    if (!query) {
      state.lastSearchTerm = "";
      state.searchResults = [];
      renderSearchResults();
      return;
    }
    state.lastSearchTerm = query;
    state.searchScope = normalizeSearchScope(
      els.searchScope && els.searchScope.value ? els.searchScope.value : state.searchScope
    );
    // `app.js` enriches this with `server_id` and a monotonic `request_id`.
    emit("channel_search", {
      channel_id: state.activeChannelId,
      scope: state.searchScope,
      query,
    });
  }

  function scheduleSearch() {
    if (searchDebounceTimer !== null) {
      clearTimeout(searchDebounceTimer);
      searchDebounceTimer = null;
    }
    const query = effectiveSearchQuery();
    state.searchQuery = query;
    if (!query) {
      state.lastSearchTerm = "";
      state.searchResults = [];
      renderSearchResults();
      return;
    }
    searchDebounceTimer = setTimeout(() => {
      searchDebounceTimer = null;
      runSearch();
    }, SEARCH_DEBOUNCE_MS);
  }

  function threadMessagePlainText(msg) {
    if (!msg || typeof msg !== "object") return "";
    if (typeof msg.plainText === "string" && msg.plainText.length > 0) return msg.plainText;
    if (typeof msg.text === "string" && msg.text.length > 0) return msg.text;
    if (Array.isArray(msg.spans)) {
      return msg.spans
        .map((span) => (span && typeof span.text === "string" ? span.text : ""))
        .join("");
    }
    return "";
  }

  function renderThreadMessageContent(container, msg) {
    container.setAttribute("dir", "auto");
    const chat = window.ZircChat;
    if (
      msg &&
      Array.isArray(msg.spans) &&
      msg.spans.length > 0 &&
      chat &&
      typeof chat.renderTextSpans === "function"
    ) {
      chat.renderTextSpans(container, msg.spans);
      return;
    }
    container.textContent = threadMessagePlainText(msg);
  }

  function buildThreadMessage(msg, isRoot) {
    const article = el("article", isRoot ? "zirc-thread-root" : "zirc-thread-message");
    if (!msg || typeof msg !== "object") return article;
    if (msg.id !== undefined && msg.id !== null && String(msg.id).length > 0) {
      article.setAttribute("data-msg-id", String(msg.id));
    }
    if (typeof msg.serverMsgId === "string" && msg.serverMsgId.length > 0) {
      article.setAttribute("data-server-msgid", msg.serverMsgId);
    }
    const header = el("header", "zirc-thread-message-header");
    const author = el("span", "zirc-thread-message-nick");
    author.setAttribute("dir", "auto");
    const prefix =
      typeof msg.senderPrefix === "string" && /^[~&@%+]$/.test(msg.senderPrefix)
        ? msg.senderPrefix
        : "";
    const displayNick = prefix + String(msg.author || "");
    author.textContent = displayNick;
    if (displayNick) author.setAttribute("title", displayNick);
    if (typeof msg.nickColor === "string" && /^#[0-9a-fA-F]{6}$/.test(msg.nickColor)) {
      author.style.color = msg.nickColor;
    }
    header.appendChild(author);
    if (typeof msg.timeLabel === "string" && msg.timeLabel.length > 0) {
      const time = el("time", "zirc-timestamp");
      time.textContent = msg.timeLabel;
      header.appendChild(time);
    }
    article.appendChild(header);
    const body = el("p", "zirc-thread-message-text");
    renderThreadMessageContent(body, msg);
    article.appendChild(body);
    return article;
  }

  function threadRootKey(thread) {
    if (!thread || !thread.root) return "";
    const root = thread.root;
    const id = root.id !== undefined && root.id !== null ? String(root.id) : "";
    const sid = typeof root.serverMsgId === "string" ? root.serverMsgId : "";
    return [
      thread.serverId !== undefined ? String(thread.serverId) : "",
      thread.channelId !== undefined ? String(thread.channelId) : "",
      id || sid,
    ].join(":");
  }

  function renderThread() {
    if (!els.threadHeader || !els.threadMessages) return;
    els.threadMessages.replaceChildren();

    if (els.threadComposer) els.threadComposer.hidden = true;

    if (!state.thread) {
      els.threadHeader.hidden = true;
      els.threadHeader.textContent = "";
      return;
    }

    const root = state.thread.root || null;
    const replies = Array.isArray(state.thread.replies) ? state.thread.replies : [];
    els.threadHeader.hidden = false;
    els.threadHeader.textContent = root
      ? t("layout.thread.title_author", { author: String(root.author || "") })
      : t("layout.thread.title");

    if (!root) {
      const missing = el("p", "zirc-thread-empty");
      missing.textContent = t("layout.thread.missing");
      els.threadMessages.appendChild(missing);
      return;
    }

    els.threadMessages.appendChild(buildThreadMessage(root, true));

    if (replies.length > 0) {
      const connector = el("div", "zirc-thread-connector");
      connector.setAttribute("aria-hidden", "true");
      els.threadMessages.appendChild(connector);
      for (const reply of replies) {
        els.threadMessages.appendChild(buildThreadMessage(reply, false));
      }
    } else {
      const empty = el("p", "zirc-thread-empty");
      empty.textContent = t("layout.thread.empty");
      els.threadMessages.appendChild(empty);
    }

    if (els.threadComposer) els.threadComposer.hidden = false;
  }

  function focusThreadComposer() {
    if (els.threadInput && typeof els.threadInput.focus === "function") {
      els.threadInput.focus();
    }
  }

  function sendThreadReply() {
    const thread = state.thread;
    if (!thread || !thread.root || !els.threadInput) return;
    const text = String(els.threadInput.value || "").trim();
    if (!text) return;
    const root = thread.root;
    const replyTarget =
      typeof root.serverMsgId === "string" && root.serverMsgId.length > 0
        ? root.serverMsgId
        : root.id !== undefined && root.id !== null && String(root.id).length > 0
          ? String(root.id)
          : null;
    if (!replyTarget) return;
    const serverId = thread.serverId !== undefined ? thread.serverId : state.activeServerId;
    const channelId = thread.channelId !== undefined ? thread.channelId : state.activeChannelId;
    emit("send_message", {
      text: text,
      reply_to: replyTarget,
      server_id: serverId,
      channel_id: channelId,
    });
    els.threadInput.value = "";
    focusThreadComposer();
  }

  function closeThread(restoreFocus = true) {
    const hadThread = Boolean(state.thread);
    state.thread = null;
    renderThread();
    if (hadThread) emit("close_thread", {});
    if (!restoreFocus) {
      state.threadFocusReturn = null;
      return;
    }
    const target = state.threadFocusReturn;
    state.threadFocusReturn = null;
    if (
      target &&
      typeof target.focus === "function" &&
      (typeof document.contains !== "function" || document.contains(target)) &&
      !target.hidden &&
      !(typeof target.closest === "function" && target.closest("[inert]"))
    ) {
      try {
        target.focus();
        return;
      } catch (_err) {
        // Fall back to the thread tab button below.
      }
    }
    if (els.tabThread && typeof els.tabThread.focus === "function") {
      els.tabThread.focus();
    }
  }

  function selectTab(tabName, focusInput = false) {
    state.activeTab = tabName;
    const tabs = [
      { name: "members", tab: els.tabMembers, panel: els.panelMembers },
      { name: "search", tab: els.tabSearch, panel: els.panelSearch },
      { name: "thread", tab: els.tabThread, panel: els.panelThread },
    ];
    const previousFocus = document.activeElement;
    const focusWasOnTab = tabs.some((t) => t.tab && t.tab === previousFocus);
    let selectedTab = null;
    for (const t of tabs) {
      if (!t.tab || !t.panel) continue;
      const selected = t.name === tabName;
      t.tab.setAttribute("aria-selected", selected ? "true" : "false");
      t.tab.setAttribute("tabindex", selected ? "0" : "-1");
      t.panel.hidden = !selected;
      if (selected) selectedTab = t.tab;
    }
    if (focusWasOnTab && selectedTab && canFocus(selectedTab)) {
      selectedTab.focus();
    }
    if (focusInput && tabName === "search" && els.searchInput) {
      els.searchInput.focus();
    }
  }

  function layoutMode() {
    if (isNarrow()) return "compact";
    if (window.innerWidth < CONTEXT_DRAWER_BREAKPOINT) return "laptop";
    return "desktop";
  }

  function modeDefaults(mode) {
    if (mode === "desktop") {
      return { sidebarCollapsed: false, contextCollapsed: false };
    }
    if (mode === "laptop") {
      return { sidebarCollapsed: false, contextCollapsed: true };
    }
    return { sidebarCollapsed: true, contextCollapsed: true };
  }

  function contextDrawerMode() {
    return window.innerWidth < CONTEXT_DRAWER_BREAKPOINT;
  }

  function sidebarDrawerOpen() {
    return isNarrow() && !state.sidebarCollapsed;
  }

  function contextDrawerOpen() {
    return contextDrawerMode() && !state.contextCollapsed;
  }

  function canFocus(node) {
    if (!node || typeof node.focus !== "function") return false;
    if (node.hidden || node.disabled) return false;
    if (typeof node.closest === "function" && node.closest("[hidden], [inert]")) {
      return false;
    }
    if (typeof document.contains === "function" && !document.contains(node)) {
      return false;
    }
    return true;
  }

  function isDisplayedForFocus(node, boundary) {
    if (!node) return false;
    if (node.hidden) return false;
    if (typeof node.closest === "function" && node.closest("[hidden], [inert]")) {
      return false;
    }
    if (typeof window.getComputedStyle !== "function") return true;
    let cursor = node;
    while (cursor && cursor !== boundary && cursor.nodeType === 1) {
      const style = window.getComputedStyle(cursor);
      if (
        style &&
        (style.display === "none" ||
          style.visibility === "hidden" ||
          style.visibility === "collapse")
      ) {
        return false;
      }
      cursor = cursor.parentElement;
    }
    return true;
  }

  function focusableIn(container) {
    if (!container) return [];
    const selector =
      'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]';
    return Array.from(container.querySelectorAll(selector)).filter((node) => {
      if (node.disabled) return false;
      if (node.type === "hidden") return false;
      if (typeof node.getAttribute === "function") {
        if (node.getAttribute("tabindex") === "-1") return false;
      }
      if (typeof node.tabIndex === "number" && node.tabIndex < 0) return false;
      return isDisplayedForFocus(node, container);
    });
  }

  function focusFirstIn(container) {
    const focusables = focusableIn(container);
    if (focusables.length === 0) return false;
    focusables[0].focus();
    return true;
  }

  function isContextTrigger(node) {
    return Boolean(
      node &&
        (node === els.btnToggleMembers ||
          node === els.btnToggleSearch ||
          node === els.btnToggleThread)
    );
  }

  function defaultContextTrigger() {
    if (state.activeTab === "thread" && els.btnToggleThread) {
      return els.btnToggleThread;
    }
    if (state.activeTab === "search" && els.btnToggleSearch) {
      return els.btnToggleSearch;
    }
    return els.btnToggleMembers || null;
  }

  function activeDrawerContainer() {
    if (contextDrawerOpen()) return els.contextPanel;
    if (sidebarDrawerOpen()) return els.sidebar;
    return null;
  }

  function focusActiveTabInContext() {
    const tab =
      state.activeTab === "search"
        ? els.tabSearch
        : state.activeTab === "thread"
          ? els.tabThread
          : els.tabMembers;
    if (canFocus(tab)) {
      tab.focus();
      return true;
    }
    if (focusFirstIn(els.contextPanel)) return true;
    if (
      els.contextPanel &&
      typeof els.contextPanel.focus === "function" &&
      canFocus(els.contextPanel)
    ) {
      els.contextPanel.focus();
      return true;
    }
    return false;
  }

  function focusSidebarTrigger() {
    if (canFocus(lastSidebarTrigger)) {
      lastSidebarTrigger.focus();
      return;
    }
    if (canFocus(els.btnExpandSidebar)) {
      els.btnExpandSidebar.focus();
    }
  }

  function focusContextTrigger() {
    if (canFocus(lastContextTrigger)) {
      lastContextTrigger.focus();
      return;
    }
    if (canFocus(els.btnToggleMembers)) {
      els.btnToggleMembers.focus();
    }
  }

  function emitLayoutState() {
    emit("layout_changed", {
      sidebar_collapsed: state.sidebarCollapsed,
      context_collapsed: state.contextCollapsed,
      sidebar_width: state.sidebarWidth,
      context_width: state.contextWidth,
      collapsed_sections: state.collapsedSections.slice(),
      rail_order: state.railOrder.slice(),
    });
  }

  function scheduleLayoutEmit() {
    if (layoutEmitTimer !== null) clearTimeout(layoutEmitTimer);
    layoutEmitTimer = setTimeout(() => {
      layoutEmitTimer = null;
      emitLayoutState();
    }, LAYOUT_EMIT_DEBOUNCE_MS);
  }

  function flushLayoutEmit() {
    if (layoutEmitTimer === null) return;
    clearTimeout(layoutEmitTimer);
    layoutEmitTimer = null;
    emitLayoutState();
  }

  function clampWidth(value, min, max, fallback) {
    const parsed = typeof value === "number" ? value : Number.parseFloat(value);
    if (!Number.isFinite(parsed)) return fallback;
    const rounded = Math.round(parsed);
    return Math.min(max, Math.max(min, rounded));
  }

  function readCssWidth(variable, min, max, fallback) {
    if (typeof window.getComputedStyle !== "function") return fallback;
    try {
      const root = document.documentElement || els.app;
      if (!root) return fallback;
      const raw = window.getComputedStyle(root).getPropertyValue(variable);
      return clampWidth(raw, min, max, fallback);
    } catch (_err) {
      return fallback;
    }
  }

  function isRtlLayout() {
    try {
      if (typeof window.getComputedStyle === "function") {
        const node = els.app || document.documentElement;
        if (node) {
          const direction = window.getComputedStyle(node).direction;
          if (direction === "rtl") return true;
          if (direction === "ltr") return false;
        }
      }
    } catch (_err) {
      // Fall through to attribute checks.
    }
    if (els.app && els.app.getAttribute && els.app.getAttribute("dir") === "rtl") {
      return true;
    }
    return Boolean(
      document.documentElement && document.documentElement.getAttribute("dir") === "rtl"
    );
  }

  function updateResizerAria() {
    if (els.sidebarResizer) {
      els.sidebarResizer.setAttribute("aria-valuemin", String(SIDEBAR_WIDTH_MIN));
      els.sidebarResizer.setAttribute("aria-valuemax", String(SIDEBAR_WIDTH_MAX));
      els.sidebarResizer.setAttribute("aria-valuenow", String(state.sidebarWidth));
    }
    if (els.contextResizer) {
      els.contextResizer.setAttribute("aria-valuemin", String(CONTEXT_WIDTH_MIN));
      els.contextResizer.setAttribute("aria-valuemax", String(CONTEXT_WIDTH_MAX));
      els.contextResizer.setAttribute("aria-valuenow", String(state.contextWidth));
    }
  }

  function applyPanelWidth(which, rawValue, options) {
    const opts = options || {};
    const isSidebar = which === "sidebar";
    const min = isSidebar ? SIDEBAR_WIDTH_MIN : CONTEXT_WIDTH_MIN;
    const max = isSidebar ? SIDEBAR_WIDTH_MAX : CONTEXT_WIDTH_MAX;
    const current = isSidebar ? state.sidebarWidth : state.contextWidth;
    const next = clampWidth(rawValue, min, max, current);
    const changed = next !== current;
    if (isSidebar) {
      state.sidebarWidth = next;
    } else {
      state.contextWidth = next;
    }
    if (els.app && els.app.style && typeof els.app.style.setProperty === "function") {
      els.app.style.setProperty(
        isSidebar ? "--zirc-sidebar-width" : "--zirc-context-width",
        `${next}px`
      );
    }
    updateResizerAria();
    if (changed && opts.emit !== false) scheduleLayoutEmit();
    return next;
  }

  // Applies persisted UI state (TASK-09.03) without emitting layout_changed so
  // startup hydration never writes back defaults over the saved state.
  function applyPersistedState(snapshot) {
    if (!snapshot || typeof snapshot !== "object") return false;
    const rawSidebar =
      snapshot.sidebar_width !== undefined ? snapshot.sidebar_width : snapshot.sidebarWidth;
    const rawContext =
      snapshot.context_width !== undefined ? snapshot.context_width : snapshot.contextWidth;
    if (rawSidebar !== undefined && rawSidebar !== null) {
      applyPanelWidth("sidebar", rawSidebar, { emit: false });
    }
    if (rawContext !== undefined && rawContext !== null) {
      applyPanelWidth("context", rawContext, { emit: false });
    }
    const sidebarCollapsed =
      snapshot.sidebar_collapsed !== undefined
        ? snapshot.sidebar_collapsed
        : snapshot.sidebarCollapsed;
    const contextCollapsed =
      snapshot.context_collapsed !== undefined
        ? snapshot.context_collapsed
        : snapshot.contextCollapsed;
    // Missing persisted collapse flags fall back to the breakpoint defaults:
    // compact (<900 px, e.g. 800x600) collapses both drawers, laptop collapses
    // the context panel, desktop keeps both panels in the grid. Explicit booleans
    // from ui-state always win.
    const defaults = modeDefaults(layoutMode());
    const nextSidebarCollapsed =
      typeof sidebarCollapsed === "boolean" ? sidebarCollapsed : defaults.sidebarCollapsed;
    const nextContextCollapsed =
      typeof contextCollapsed === "boolean" ? contextCollapsed : defaults.contextCollapsed;
    setSidebarCollapsed(nextSidebarCollapsed, {
      emitState: false,
      restoreFocus: false,
      focus: false,
    });
    setContextCollapsed(nextContextCollapsed, {
      emitState: false,
      restoreFocus: false,
      focus: false,
    });
    const sections =
      snapshot.collapsed_sections !== undefined
        ? snapshot.collapsed_sections
        : snapshot.collapsedSections;
    if (Array.isArray(sections)) {
      state.collapsedSections = normalizeCollapsedSections(sections);
      syncSectionState();
    }
    const rail = snapshot.rail_order !== undefined ? snapshot.rail_order : snapshot.railOrder;
    if (Array.isArray(rail)) {
      const sanitized = rail.filter(function (key) {
        return typeof key === "string" && key.length > 0 && key.length <= 128;
      });
      if (state.servers.length > 0) {
        state.railOrder = sanitized.filter(function (key) {
          return state.servers.some(function (srv) {
            return serverRailKey(srv) === key;
          });
        });
      } else {
        state.railOrder = sanitized;
      }
    }
    updateResizerAria();
    updateBackdrop();
    renderServers();
    return true;
  }

  function setPanelWidths(widths) {
    if (!widths || typeof widths !== "object") return;
    const rawSidebar =
      widths.sidebar_width !== undefined ? widths.sidebar_width : widths.sidebarWidth;
    const rawContext =
      widths.context_width !== undefined ? widths.context_width : widths.contextWidth;
    let changed = false;
    if (rawSidebar !== undefined && rawSidebar !== null) {
      const before = state.sidebarWidth;
      applyPanelWidth("sidebar", rawSidebar, { emit: false });
      if (state.sidebarWidth !== before) changed = true;
    }
    if (rawContext !== undefined && rawContext !== null) {
      const before = state.contextWidth;
      applyPanelWidth("context", rawContext, { emit: false });
      if (state.contextWidth !== before) changed = true;
    }
    if (changed) scheduleLayoutEmit();
  }

  function releaseActivePointerCapture() {
    if (!activeDrag) return;
    const resizer = activeDrag.resizer;
    if (
      resizer &&
      activeDrag.pointerId !== undefined &&
      activeDrag.pointerId !== null &&
      typeof resizer.releasePointerCapture === "function"
    ) {
      try {
        resizer.releasePointerCapture(activeDrag.pointerId);
      } catch (_err) {
        // Pointer capture may already be released by the browser.
      }
    }
  }

  function endActiveDrag() {
    if (!activeDrag) return;
    const resizer = activeDrag.resizer;
    releaseActivePointerCapture();
    if (resizer && resizer.classList) {
      resizer.classList.remove("is-dragging");
    }
    if (els.app && els.app.classList) {
      els.app.classList.remove("is-resizing");
    }
    activeDrag = null;
  }

  function cancelActiveDrag() {
    if (!activeDrag) return;
    endActiveDrag();
    flushLayoutEmit();
  }

  function samePointer(event) {
    if (!activeDrag) return false;
    if (activeDrag.pointerId === undefined || activeDrag.pointerId === null) return true;
    if (event.pointerId === undefined || event.pointerId === null) return true;
    return event.pointerId === activeDrag.pointerId;
  }

  function startResizerDrag(which, event) {
    if (isNarrow()) return;
    if (typeof event.button === "number" && event.button !== 0) return;
    const resizer = which === "sidebar" ? els.sidebarResizer : els.contextResizer;
    if (!resizer) return;
    if (typeof event.preventDefault === "function") event.preventDefault();
    activeDrag = {
      which,
      resizer,
      pointerId: event.pointerId,
      startX: typeof event.clientX === "number" ? event.clientX : 0,
      startWidth: which === "sidebar" ? state.sidebarWidth : state.contextWidth,
    };
    if (
      event.pointerId !== undefined &&
      event.pointerId !== null &&
      typeof resizer.setPointerCapture === "function"
    ) {
      try {
        resizer.setPointerCapture(event.pointerId);
      } catch (_err) {
        // Element-level move/up listeners below still handle the drag.
      }
    }
    if (resizer.classList) resizer.classList.add("is-dragging");
    if (els.app && els.app.classList) els.app.classList.add("is-resizing");
  }

  function handleResizerPointerMove(event) {
    if (!activeDrag || !samePointer(event)) return;
    if (isNarrow()) {
      cancelActiveDrag();
      return;
    }
    if (event.cancelable && typeof event.preventDefault === "function") {
      event.preventDefault();
    }
    const clientX = typeof event.clientX === "number" ? event.clientX : activeDrag.startX;
    const deltaX = clientX - activeDrag.startX;
    const sign = isRtlLayout() ? -1 : 1;
    const factor = activeDrag.which === "sidebar" ? 1 : -1;
    const next = activeDrag.startWidth + sign * factor * deltaX;
    applyPanelWidth(activeDrag.which, next);
  }

  function handleResizerPointerUp(event) {
    if (!activeDrag || !samePointer(event)) return;
    endActiveDrag();
    flushLayoutEmit();
  }

  function handleResizerPointerCancel(event) {
    if (!activeDrag) return;
    if (event && !samePointer(event)) return;
    endActiveDrag();
    flushLayoutEmit();
  }

  function handleResizerKeydown(which, event) {
    if (isNarrow()) return;
    const key = event.key;
    if (key !== "ArrowLeft" && key !== "ArrowRight" && key !== "Home") return;
    const isSidebar = which === "sidebar";
    if (key === "Home") {
      event.preventDefault();
      applyPanelWidth(which, isSidebar ? SIDEBAR_WIDTH_DEFAULT : CONTEXT_WIDTH_DEFAULT);
      return;
    }
    event.preventDefault();
    const direction = key === "ArrowRight" ? 1 : -1;
    const sign = isRtlLayout() ? -1 : 1;
    const factor = isSidebar ? 1 : -1;
    const current = isSidebar ? state.sidebarWidth : state.contextWidth;
    applyPanelWidth(which, current + direction * sign * factor * RESIZER_KEY_STEP);
  }

  function resetPanelWidth(which) {
    applyPanelWidth(
      which,
      which === "sidebar" ? SIDEBAR_WIDTH_DEFAULT : CONTEXT_WIDTH_DEFAULT
    );
  }

  function setNodeInert(node, inert) {
    if (!node || typeof node.setAttribute !== "function") return;
    if (inert) {
      node.setAttribute("inert", "");
      node.setAttribute("aria-hidden", "true");
    } else {
      node.removeAttribute("inert");
      node.removeAttribute("aria-hidden");
    }
  }

  function applyDrawerIsolation(sidebarOpen, contextOpen) {
    const anyOpen = sidebarOpen || contextOpen;
    const zones = [
      { node: els.rail, active: false },
      { node: els.sidebar, active: sidebarOpen },
      { node: els.main, active: false },
      { node: els.contextPanel, active: contextOpen },
      { node: els.sidebarResizer, active: false },
      { node: els.contextResizer, active: false },
    ];
    if (anyOpen && document.activeElement && typeof document.activeElement.closest === "function") {
      for (const zone of zones) {
        if (
          zone.node &&
          !zone.active &&
          typeof zone.node.contains === "function" &&
          zone.node.contains(document.activeElement)
        ) {
          try {
            document.activeElement.blur();
          } catch (_err) {
            // Blur is best-effort; the background becomes inert below.
          }
          break;
        }
      }
    }
    for (const zone of zones) {
      setNodeInert(zone.node, anyOpen && !zone.active);
    }
    if (els.contextPanel) {
      if (contextOpen) {
        els.contextPanel.setAttribute("role", "dialog");
        els.contextPanel.setAttribute("aria-modal", "true");
        els.contextPanel.setAttribute("tabindex", "-1");
      } else {
        els.contextPanel.removeAttribute("role");
        els.contextPanel.removeAttribute("aria-modal");
        els.contextPanel.removeAttribute("tabindex");
      }
    }
  }

  function updateBackdrop() {
    if (!els.app) return;
    const sidebarOpen = sidebarDrawerOpen();
    const contextOpen = contextDrawerOpen();
    els.app.classList.toggle("sidebar-collapsed", state.sidebarCollapsed);
    els.app.classList.toggle("context-collapsed", state.contextCollapsed);
    els.app.classList.toggle("sidebar-open", sidebarOpen);
    els.app.classList.toggle("context-open", contextOpen);

    const sidebarExpanded = state.sidebarCollapsed ? "false" : "true";
    const contextExpanded = state.contextCollapsed ? "false" : "true";
    if (els.btnCollapseSidebar) {
      els.btnCollapseSidebar.setAttribute("aria-expanded", sidebarExpanded);
    }
    if (els.btnExpandSidebar) {
      els.btnExpandSidebar.hidden = !state.sidebarCollapsed;
      els.btnExpandSidebar.setAttribute("aria-expanded", sidebarExpanded);
    }
    if (els.btnToggleMembers) {
      els.btnToggleMembers.setAttribute("aria-expanded", contextExpanded);
    }
    if (els.btnToggleSearch) {
      els.btnToggleSearch.setAttribute("aria-expanded", contextExpanded);
    }
    if (els.btnToggleThread) {
      els.btnToggleThread.setAttribute("aria-expanded", contextExpanded);
    }
    if (els.backdrop) {
      els.backdrop.hidden = !(sidebarOpen || contextOpen);
    }
    applyDrawerIsolation(sidebarOpen, contextOpen);
  }

  function setSidebarCollapsed(collapsed, options) {
    const opts = options || {};
    if (state.sidebarCollapsed === collapsed) {
      updateBackdrop();
      return;
    }
    const narrow = isNarrow();
    if (!collapsed && opts.trigger) {
      lastSidebarTrigger = opts.trigger;
    }

    // Only one drawer may be open at a time in compact mode.
    if (narrow && !collapsed && !state.contextCollapsed) {
      setContextCollapsed(true, { restoreFocus: false, emitState: false });
    }

    const active = document.activeElement;
    const focusInsideSidebar = Boolean(
      els.sidebar &&
        active &&
        typeof els.sidebar.contains === "function" &&
        els.sidebar.contains(active)
    );
    const expandFocused =
      active === els.btnExpandSidebar ||
      active === document.body ||
      active === document.documentElement;
    state.sidebarCollapsed = collapsed;
    updateBackdrop();

    if (!collapsed) {
      if (
        opts.focus !== false &&
        (narrow || (opts.trigger === els.btnExpandSidebar && expandFocused))
      ) {
        focusFirstIn(els.sidebar);
      }
    } else if (opts.restoreFocus !== false && (narrow || focusInsideSidebar)) {
      focusSidebarTrigger();
    }
    if (opts.emitState !== false) emitLayoutState();
  }

  function setContextCollapsed(collapsed, options) {
    const opts = options || {};
    if (state.contextCollapsed === collapsed) {
      updateBackdrop();
      return;
    }
    const narrow = isNarrow();
    const drawerMode = contextDrawerMode();
    if (!collapsed) {
      const active = document.activeElement;
      const trigger =
        opts.trigger ||
        (isContextTrigger(active) ? active : null) ||
        defaultContextTrigger();
      if (trigger) lastContextTrigger = trigger;
    }

    // Only one drawer may be open at a time in compact mode.
    if (narrow && !collapsed && !state.sidebarCollapsed) {
      setSidebarCollapsed(true, { restoreFocus: false, emitState: false });
    }

    const active = document.activeElement;
    const focusInsideContext = Boolean(
      els.contextPanel &&
        active &&
        typeof els.contextPanel.contains === "function" &&
        els.contextPanel.contains(active)
    );
    state.contextCollapsed = collapsed;
    updateBackdrop();

    if (!collapsed) {
      if (drawerMode && opts.focus !== false) focusActiveTabInContext();
    } else if (
      opts.restoreFocus === true ||
      (opts.restoreFocus !== false && focusInsideContext)
    ) {
      focusContextTrigger();
    }
    if (opts.emitState !== false) emitLayoutState();
  }

  function handleResize() {
    if (activeDrag && isNarrow()) cancelActiveDrag();
    const mode = layoutMode();
    if (mode === activeMode) {
      updateBackdrop();
      return;
    }
    if (activeDrag) cancelActiveDrag();
    activeMode = mode;
    const defaults = modeDefaults(mode);
    state.sidebarCollapsed = defaults.sidebarCollapsed;
    state.contextCollapsed = defaults.contextCollapsed;
    updateBackdrop();

    const active = document.activeElement;
    const focusInSidebar = Boolean(
      active &&
        els.sidebar &&
        typeof els.sidebar.contains === "function" &&
        els.sidebar.contains(active)
    );
    const focusInContext = Boolean(
      active &&
        els.contextPanel &&
        typeof els.contextPanel.contains === "function" &&
        els.contextPanel.contains(active)
    );
    if (focusInSidebar && state.sidebarCollapsed) {
      focusSidebarTrigger();
    } else if (focusInContext && state.contextCollapsed) {
      focusContextTrigger();
    }
    emitLayoutState();
  }

  function hasHigherOverlay() {
    if (
      document.querySelector(
        ".zirc-modal-backdrop, .zirc-quick-switcher, .zirc-context-menu"
      )
    ) {
      return true;
    }
    for (const selector of ["#topic-popover", "#zirc-help-popover"]) {
      const overlay = document.querySelector(selector);
      if (overlay && !overlay.hidden) return true;
    }
    const autocomplete = document.getElementById("autocomplete-popup");
    if (
      autocomplete &&
      !autocomplete.hidden &&
      autocomplete.childElementCount > 0
    ) {
      return true;
    }
    return false;
  }

  function handleLayoutEscape(event) {
    if (event.defaultPrevented) return;
    const target = event.target;
    if (
      target &&
      typeof target.closest === "function" &&
      target.closest(".zirc-modal-backdrop, .zirc-quick-switcher")
    ) {
      return;
    }
    if (hasHigherOverlay()) return;
    const inThreadPanel =
      target &&
      typeof target.closest === "function" &&
      Boolean(target.closest("#panel-thread, #thread-composer"));
    if (
      state.thread &&
      (state.activeTab === "thread" || inThreadPanel)
    ) {
      event.preventDefault();
      closeThread(true);
      return;
    }
    if (contextDrawerOpen()) {
      event.preventDefault();
      setContextCollapsed(true, { restoreFocus: true });
      return;
    }
    if (sidebarDrawerOpen()) {
      event.preventDefault();
      setSidebarCollapsed(true, { restoreFocus: true });
    }
  }

  function updateSendAvailability() {
    if (!els.sendBtn) return;
    const hasTarget = Boolean(state.activeServerId && state.activeChannelId);
    els.sendBtn.setAttribute("aria-disabled", hasTarget ? "false" : "true");
    if (hasTarget) {
      els.sendBtn.removeAttribute("title");
    } else {
      els.sendBtn.title = t("layout.send.no_channel");
    }
  }

  function isSendDisabledFromEvent(event) {
    if (!els.sendBtn || els.sendBtn.getAttribute("aria-disabled") !== "true") return false;
    const target = event.target;
    if (!(target instanceof Element)) return false;
    if (event.type === "click") {
      return Boolean(target.closest("#btn-send-message"));
    }
    if (event.type === "keydown") {
      if (event.key !== "Enter" || event.shiftKey) return false;
      if (target.id !== "composer-input") return false;
      const popup = document.getElementById("autocomplete-popup");
      return !popup || popup.hidden;
    }
    return false;
  }

  function trapFocus(container, event) {
    if (event.key !== "Tab" || !container) return;
    const isDrawer = container === els.sidebar ? sidebarDrawerOpen() : contextDrawerOpen();
    if (!isDrawer) return;
    const focusables = focusableIn(container);
    if (focusables.length === 0) {
      event.preventDefault();
      if (canFocus(container) && typeof container.focus === "function") {
        container.focus();
      }
      return;
    }
    lastTrapShift = Boolean(event.shiftKey);
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    const active = document.activeElement;
    const index = focusables.indexOf(active);
    if (index === -1) {
      event.preventDefault();
      (event.shiftKey ? last : first).focus();
      return;
    }
    if (event.shiftKey && index === 0) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && index === focusables.length - 1) {
      event.preventDefault();
      first.focus();
    }
  }

  function isOverlayFocusTarget(target) {
    if (!target || typeof target.closest !== "function") return false;
    return Boolean(
      target.closest(
        ".zirc-context-menu, .zirc-modal-backdrop, .zirc-quick-switcher, #topic-popover, #zirc-help-popover, .zirc-autocomplete"
      )
    );
  }

  function handleDocumentFocusIn(event) {
    const container = activeDrawerContainer();
    if (!container) return;
    const target = event ? event.target : null;
    if (
      target &&
      (target === container ||
        (typeof container.contains === "function" && container.contains(target)))
    ) {
      return;
    }
    if (isOverlayFocusTarget(target)) return;
    const focusables = focusableIn(container);
    if (focusables.length === 0) {
      if (canFocus(container) && typeof container.focus === "function") {
        container.focus();
      }
      return;
    }
    const next = lastTrapShift
      ? focusables[focusables.length - 1]
      : focusables[0];
    if (next && typeof next.focus === "function") next.focus();
  }

  function bindEvents() {
    els.btnAddServer?.addEventListener("click", () => emit("open_add_server"));
    els.btnOpenSettings?.addEventListener("click", () => emit("open_settings"));
    els.btnServerMenu?.addEventListener("click", handleServerMenuClick);
    els.sidebarHeader?.addEventListener("contextmenu", handleServerHeaderContextMenu);

    els.btnCollapseSidebar?.addEventListener("click", () => setSidebarCollapsed(true));
    els.btnExpandSidebar?.addEventListener("click", () =>
      setSidebarCollapsed(false, { trigger: els.btnExpandSidebar })
    );

    els.btnToggleMembers?.addEventListener("click", () => {
      if (state.contextCollapsed) {
        setContextCollapsed(false, { trigger: els.btnToggleMembers });
      } else {
        setContextCollapsed(true, { restoreFocus: true });
      }
    });
    els.btnCloseContext?.addEventListener("click", () =>
      setContextCollapsed(true, { restoreFocus: true })
    );

    els.btnToggleSearch?.addEventListener("click", () => {
      setContextCollapsed(false, { trigger: els.btnToggleSearch });
      selectTab("search", true);
    });

    els.sidebarResizer?.addEventListener("pointerdown", (e) =>
      startResizerDrag("sidebar", e)
    );
    els.contextResizer?.addEventListener("pointerdown", (e) =>
      startResizerDrag("context", e)
    );
    els.sidebarResizer?.addEventListener("dblclick", (e) => {
      e.preventDefault();
      resetPanelWidth("sidebar");
    });
    els.contextResizer?.addEventListener("dblclick", (e) => {
      e.preventDefault();
      resetPanelWidth("context");
    });
    els.sidebarResizer?.addEventListener("keydown", (e) =>
      handleResizerKeydown("sidebar", e)
    );
    els.contextResizer?.addEventListener("keydown", (e) =>
      handleResizerKeydown("context", e)
    );
    window.addEventListener("pointermove", handleResizerPointerMove);
    window.addEventListener("pointerup", handleResizerPointerUp);
    window.addEventListener("pointercancel", handleResizerPointerCancel);
    window.addEventListener("blur", handleResizerPointerCancel);

    els.filterInput?.addEventListener("input", (e) => {
      state.filterText = e.target.value;
      renderSidebar();
    });

    els.membersFilterInput?.addEventListener("input", (e) => {
      state.membersFilter = e.target.value;
      state.membersVisibleLimit = MEMBERS_PAGE_SIZE;
      renderMembers();
    });

    els.searchInput?.addEventListener("input", () => {
      scheduleSearch();
    });

    els.searchScope?.addEventListener("change", (e) => {
      state.searchScope = normalizeSearchScope(e.target.value);
      if (searchDebounceTimer !== null) {
        clearTimeout(searchDebounceTimer);
        searchDebounceTimer = null;
      }
      if (effectiveSearchQuery()) {
        runSearch();
      } else {
        state.lastSearchTerm = "";
        state.searchResults = [];
        renderSearchResults();
      }
    });

    const handleSearchDateChange = () => {
      if (searchDebounceTimer !== null) {
        clearTimeout(searchDebounceTimer);
        searchDebounceTimer = null;
      }
      runSearch();
    };
    els.searchAfterDate?.addEventListener("change", handleSearchDateChange);
    els.searchBeforeDate?.addEventListener("change", handleSearchDateChange);

    els.backdrop?.addEventListener("click", () => {
      if (contextDrawerOpen()) {
        setContextCollapsed(true, { restoreFocus: true });
      }
      if (sidebarDrawerOpen()) {
        setSidebarCollapsed(true, { restoreFocus: true });
      }
    });

    for (const toggle of document.querySelectorAll(".zirc-section-toggle")) {
      toggle.addEventListener("click", () => {
        toggleSection(sectionKeyForToggle(toggle));
      });
    }

    els.threadSend?.addEventListener("click", () => sendThreadReply());
    els.threadInput?.addEventListener("keydown", (event) => {
      if (event.key === "Escape" || event.key === "Esc") {
        event.preventDefault();
        event.stopPropagation();
        closeThread(true);
        return;
      }
      if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
        event.preventDefault();
        sendThreadReply();
      }
    });

    const tabOrder = ["members", "search", "thread"];
    const tabButtons = [els.tabMembers, els.tabSearch, els.tabThread];
    tabButtons.forEach((btn, idx) => {
      if (!btn) return;
      btn.addEventListener("click", () => selectTab(tabOrder[idx], idx === 1));
      btn.addEventListener("keydown", (e) => {
        if (e.key === "ArrowRight") {
          e.preventDefault();
          const next = (idx + 1) % tabOrder.length;
          selectTab(tabOrder[next]);
          tabButtons[next]?.focus();
        } else if (e.key === "ArrowLeft") {
          e.preventDefault();
          const prev = (idx - 1 + tabOrder.length) % tabOrder.length;
          selectTab(tabOrder[prev]);
          tabButtons[prev]?.focus();
        } else if (e.key === "Home" || e.key === "End") {
          e.preventDefault();
          const target = e.key === "Home" ? 0 : tabOrder.length - 1;
          selectTab(tabOrder[target]);
          tabButtons[target]?.focus();
        }
      });
    });

    els.sidebar?.addEventListener("keydown", (e) => trapFocus(els.sidebar, e));
    els.contextPanel?.addEventListener("keydown", (e) => trapFocus(els.contextPanel, e));
    document.addEventListener("focusin", handleDocumentFocusIn);

    // Ctrl+F (and its rebinding) is dispatched by the central shortcut
    // registry in shortcuts.js; only contextual Escape layering lives here.
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && !e.shiftKey) {
        handleLayoutEscape(e);
      }
    });

    // Guard send actions when no server/channel is active without relying on
    // the native `disabled` attribute (keeps the button focusable and composable
    // with composer.js, which is not part of this module).
    document.addEventListener(
      "click",
      (e) => {
        if (!isSendDisabledFromEvent(e)) return;
        e.preventDefault();
        e.stopPropagation();
      },
      true
    );
    document.addEventListener(
      "keydown",
      (e) => {
        if (!isSendDisabledFromEvent(e)) return;
        e.preventDefault();
        e.stopPropagation();
      },
      true
    );

    window.addEventListener("resize", handleResize);
  }

  function init() {
    els.app = document.getElementById("app");
    els.announcer = document.getElementById("live-announcer");
    els.serverList = document.getElementById("server-list");
    els.rail = document.getElementById("server-rail");
    els.main = document.getElementById("chat-area");
    els.sidebar = document.getElementById("sidebar");
    els.sidebarHeader = document.querySelector(".zirc-sidebar-header");
    els.serverName = document.getElementById("sidebar-server-name");
    els.connectionStatus = document.getElementById("sidebar-connection-status");
    els.btnServerMenu = document.getElementById("btn-server-menu");
    els.filterInput = document.getElementById("sidebar-filter-input");
    els.listFavorites = document.getElementById("list-favorites");
    els.listChannels = document.getElementById("list-channels");
    els.listDms = document.getElementById("list-dms");
    els.sectionToggles = {};
    for (const toggle of document.querySelectorAll(".zirc-section-toggle")) {
      const key = sectionKeyForToggle(toggle);
      if (key) els.sectionToggles[key] = toggle;
    }
    els.sectionCounts = {
      favorites: document.getElementById("count-favorites"),
      channels: document.getElementById("count-channels"),
      dms: document.getElementById("count-dms"),
    };
    els.btnAddServer = document.getElementById("btn-add-server");
    els.btnOpenSettings = document.getElementById("btn-open-settings");
    els.btnCollapseSidebar = document.getElementById("btn-collapse-sidebar");
    els.btnExpandSidebar = document.getElementById("btn-expand-sidebar");
    els.btnToggleSearch = document.getElementById("btn-toggle-search");
    els.btnToggleMembers = document.getElementById("btn-toggle-members");
    els.btnToggleThread = document.getElementById("btn-toggle-thread");
    els.contextPanel = document.getElementById("context-panel");
    els.btnCloseContext = document.getElementById("btn-close-context");
    els.tabMembers = document.getElementById("tab-members");
    els.tabSearch = document.getElementById("tab-search");
    els.tabThread = document.getElementById("tab-thread");
    els.panelMembers = document.getElementById("panel-members");
    els.panelSearch = document.getElementById("panel-search");
    els.panelThread = document.getElementById("panel-thread");
    els.membersGroups = document.getElementById("members-groups");
    els.membersFilterInput = document.getElementById("members-filter-input");
    els.membersCount = document.getElementById("members-count");
    els.searchInput = document.getElementById("channel-search-input");
    els.searchScope = document.getElementById("search-scope");
    els.searchAfterDate = document.getElementById("search-after-date");
    els.searchBeforeDate = document.getElementById("search-before-date");
    els.searchResults = document.getElementById("search-results-list");
    els.threadHeader = document.getElementById("thread-header");
    els.threadMessages = document.getElementById("thread-messages");
    els.threadComposer = document.getElementById("thread-composer");
    els.threadInput = document.getElementById("thread-composer-input");
    els.threadSend = document.getElementById("btn-thread-send");
    els.backdrop = document.getElementById("drawer-backdrop");
    els.sendBtn = document.getElementById("btn-send-message");
    els.sidebarResizer = document.getElementById("sidebar-resizer");
    els.contextResizer = document.getElementById("context-resizer");

    activeMode = layoutMode();
    const defaults = modeDefaults(activeMode);
    state.sidebarCollapsed = defaults.sidebarCollapsed;
    state.contextCollapsed = defaults.contextCollapsed;
    state.sidebarWidth = readCssWidth(
      "--zirc-sidebar-width",
      SIDEBAR_WIDTH_MIN,
      SIDEBAR_WIDTH_MAX,
      SIDEBAR_WIDTH_DEFAULT
    );
    state.contextWidth = readCssWidth(
      "--zirc-context-width",
      CONTEXT_WIDTH_MIN,
      CONTEXT_WIDTH_MAX,
      CONTEXT_WIDTH_DEFAULT
    );

    bindEvents();
    updateResizerAria();
    updateBackdrop();
    renderServers();
    renderSidebar();
    renderMembers();
    updateSendAvailability();
    initDndToggle();
    document.addEventListener("zirc:locale-changed", function () {
      renderServers();
      renderSidebar();
      renderMembers();
      renderSearchResults();
      renderThread();
      updateSendAvailability();
      updateDndButton();
    });
  }

  function dndLabel() {
    return t("settings.notifications.dnd.label");
  }

  function updateDndButton() {
    const btn = els.btnDndToggle;
    if (!btn) return;
    const active = Boolean(state.dnd);
    const label = dndLabel();
    btn.setAttribute("aria-pressed", active ? "true" : "false");
    btn.setAttribute("aria-label", label);
    btn.setAttribute("title", label);
    btn.classList.toggle("is-active", active);
  }

  function setDnd(active, opts) {
    const next = Boolean(active);
    const changed = state.dnd !== next;
    state.dnd = next;
    updateDndButton();
    const shouldEmit = Boolean(opts && opts.emit);
    if (shouldEmit && changed) {
      emit("set_dnd", { active: next });
      document.dispatchEvent(new CustomEvent("zirc:dnd-changed", { detail: { active: next } }));
    }
    return state.dnd;
  }

  function setSelfAway(away) {
    const next = Boolean(away);
    state.selfAway = next;
    const badge = document.getElementById("self-away-badge");
    if (badge) badge.hidden = !next;
    const dot = document.getElementById("self-status-dot");
    if (dot) dot.classList.toggle("is-away", next);
  }

  function initDndToggle() {
    const footer = document.querySelector(".zirc-sidebar-footer");
    if (!footer) return;
    let btn = document.getElementById("btn-dnd-toggle");
    if (!btn) {
      btn = el("button", "zirc-dnd-toggle", {
        id: "btn-dnd-toggle",
        type: "button",
        "aria-pressed": state.dnd ? "true" : "false",
        "aria-label": dndLabel(),
        title: dndLabel(),
      });
      btn.textContent = "DND";
      footer.appendChild(btn);
    }
    els.btnDndToggle = btn;
    btn.addEventListener("click", function () {
      setDnd(!state.dnd, { emit: true });
    });
    updateDndButton();
  }

  window.zircLayout = {
    setServers(servers, activeServerId, activeChannelId) {
      state.servers = Array.isArray(servers) ? servers : [];
      if (activeServerId !== undefined) state.activeServerId = activeServerId;
      if (activeChannelId !== undefined) state.activeChannelId = activeChannelId;
      renderServers();
      renderSidebar();
      updateSendAvailability();
    },
    setMembers(members) {
      state.members = Array.isArray(members) ? members : [];
      renderMembers();
    },
    setSelf(nick, prefix) {
      state.selfNick = typeof nick === "string" ? nick.trim() : "";
      if (prefix !== undefined) {
        state.selfPrefix = typeof prefix === "string" ? prefix.trim() : "";
      }
      renderMembers();
    },
    setSearchResults(results) {
      state.searchResults = Array.isArray(results) ? results : [];
      renderSearchResults();
    },
    setThread(thread) {
      if (!thread) {
        state.thread = null;
        renderThread();
        return;
      }
      const previousKey = threadRootKey(state.thread);
      const nextKey = threadRootKey(thread);
      const opening = previousKey !== nextKey || !state.thread;
      if (opening) {
        const active = document.activeElement;
        if (
          active &&
          active !== document.body &&
          active !== document.documentElement
        ) {
          state.threadFocusReturn = active;
        }
        if (els.threadInput) els.threadInput.value = "";
      }
      state.thread = thread;
      renderThread();
      if (opening) {
        selectTab("thread");
        setContextCollapsed(false, {
          trigger: els.btnToggleThread || defaultContextTrigger(),
        });
        if (thread.root) focusThreadComposer();
      }
    },
    closeThread,
    getThread() {
      return state.thread;
    },
    announce,
    selectServerIndex,
    selectTab,
    setContextCollapsed,
    setPanelWidths,
    applyPersistedState,
    setDnd,
    isDnd() {
      return Boolean(state.dnd);
    },
    setSelfAway,
    getState() {
      return {
        ...state,
        collapsedSections: state.collapsedSections.slice(),
        railOrder: state.railOrder.slice(),
      };
    },
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
