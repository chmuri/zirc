"use strict";

/**
 * zirc Layout Controller (Zones 1, 2, and 4)
 * Pure ES2020+ DOM management with strict XSS safety (textContent only).
 */
(() => {
  const NARROW_BREAKPOINT = 960;

  const STATUS_META = {
    connected: { shape: "●", label: "połączony", cls: "status-connected" },
    connecting: { shape: "◐", label: "łączenie", cls: "status-connecting" },
    disconnected: { shape: "○", label: "rozłączony", cls: "status-disconnected" },
    error: { shape: "▲", label: "błąd połączenia", cls: "status-error" },
  };

  const RANK_GROUPS = [
    { key: "op", prefix: "@", label: "Operatorzy (@)" },
    { key: "halfop", prefix: "%", label: "Półoperatorzy (%)" },
    { key: "voice", prefix: "+", label: "Z głosem (+)" },
    { key: "regular", prefix: "", label: "Użytkownicy" },
  ];

  const state = {
    servers: [],
    activeServerId: null,
    activeChannelId: null,
    sidebarCollapsed: false,
    contextCollapsed: false,
    activeTab: "members",
    filterText: "",
    members: [],
    searchResults: [],
    thread: null,
  };

  const els = {};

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

  function renderServers() {
    const list = els.serverList;
    if (!list) return;
    list.replaceChildren();

    for (const srv of state.servers) {
      const meta = STATUS_META[srv.status] || STATUS_META.disconnected;
      const isActive = srv.id === state.activeServerId;
      const li = el("li", "server-item", { role: "listitem" });

      const labelParts = [srv.name || srv.id, `status: ${meta.label}`];
      if (srv.mentions > 0) labelParts.push(`wzmianki: ${srv.mentions}`);
      else if (srv.unread > 0) labelParts.push(`nieprzeczytane: ${srv.unread}`);

      const btn = el(
        "button",
        `server-btn${isActive ? " is-active" : ""}`,
        {
          type: "button",
          "aria-label": labelParts.join(", "),
          "aria-current": isActive ? "true" : "false",
          "data-server-id": srv.id,
        }
      );

      const mono = el("span", "server-monogram");
      mono.textContent = monogram(srv.name || srv.id);
      btn.appendChild(mono);

      const dot = el("span", `server-status-dot ${meta.cls}`, {
        "aria-hidden": "true",
        title: meta.label,
      });
      dot.textContent = meta.shape;
      btn.appendChild(dot);

      if (srv.mentions > 0) {
        const badge = el("span", "badge badge-mention", { "aria-hidden": "true" });
        badge.textContent = srv.mentions > 99 ? "99+" : String(srv.mentions);
        btn.appendChild(badge);
      } else if (srv.unread > 0) {
        const dotUnread = el("span", "badge-unread-dot", { "aria-hidden": "true" });
        btn.appendChild(dotUnread);
      }

      btn.addEventListener("click", () => {
        state.activeServerId = srv.id;
        renderServers();
        renderSidebar();
        emit("select_server", { server_id: srv.id });
        announce(`Wybrano sieć ${srv.name || srv.id}`);
      });

      li.appendChild(btn);
      list.appendChild(li);
    }
  }

  function buildChannelItem(ch) {
    const li = el("li", "channel-item", { role: "listitem" });
    const isActive = ch.id === state.activeChannelId;

    const labelParts = [ch.name || ch.id];
    if (ch.mentions > 0) labelParts.push(`wzmianki: ${ch.mentions}`);
    else if (ch.unread > 0) labelParts.push(`nieprzeczytane: ${ch.unread}`);

    const btn = el(
      "button",
      `channel-btn${isActive ? " is-active" : ""}${ch.unread > 0 ? " is-unread" : ""}`,
      {
        type: "button",
        "aria-label": labelParts.join(", "),
        "aria-current": isActive ? "true" : "false",
        "data-channel-id": ch.id,
      }
    );

    const prefix = el("span", "channel-prefix", { "aria-hidden": "true" });
    prefix.textContent = ch.kind === "dm" ? "@" : "#";
    btn.appendChild(prefix);

    const name = el("span", "channel-name");
    name.textContent = ch.name || ch.id;
    btn.appendChild(name);

    if (ch.mentions > 0) {
      const badge = el("span", "badge badge-mention", { "aria-hidden": "true" });
      badge.textContent = ch.mentions > 99 ? "99+" : String(ch.mentions);
      btn.appendChild(badge);
    } else if (ch.unread > 0) {
      const badge = el("span", "badge badge-unread", { "aria-hidden": "true" });
      badge.textContent = ch.unread > 99 ? "99+" : String(ch.unread);
      btn.appendChild(badge);
    }

    btn.addEventListener("click", () => {
      state.activeChannelId = ch.id;
      renderSidebar();
      emit("select_channel", { server_id: state.activeServerId, channel_id: ch.id });
      announce(`Otwarto ${ch.name || ch.id}`);
      if (isNarrow()) {
        setSidebarCollapsed(true);
      }
    });

    li.appendChild(btn);
    return li;
  }

  function renderSidebar() {
    const active = state.servers.find((s) => s.id === state.activeServerId);
    if (els.serverName) {
      els.serverName.textContent = active ? active.name : "zirc";
    }
    if (els.connectionStatus) {
      const meta = STATUS_META[active?.status] || STATUS_META.disconnected;
      els.connectionStatus.textContent = meta.shape;
      els.connectionStatus.className = `status-badge ${meta.cls}`;
      els.connectionStatus.setAttribute("aria-label", `Status połączenia: ${meta.label}`);
    }

    const q = state.filterText.trim().toLowerCase();
    const channels = active?.channels || [];
    const filtered = q
      ? channels.filter((c) => (c.name || "").toLowerCase().includes(q))
      : channels;

    const favorites = filtered.filter((c) => c.favorite);
    const regular = filtered.filter((c) => !c.favorite && c.kind !== "dm");
    const dms = filtered.filter((c) => !c.favorite && c.kind === "dm");

    const populate = (ul, items) => {
      if (!ul) return;
      ul.replaceChildren();
      for (const ch of items) ul.appendChild(buildChannelItem(ch));
    };

    populate(els.listFavorites, favorites);
    populate(els.listChannels, regular);
    populate(els.listDms, dms);
  }

  function renderMembers() {
    const container = els.membersGroups;
    if (!container) return;
    container.replaceChildren();

    const buckets = { op: [], halfop: [], voice: [], regular: [] };
    for (const m of state.members) {
      if (m.rank === "@" || m.rank === "op") buckets.op.push(m);
      else if (m.rank === "%" || m.rank === "halfop") buckets.halfop.push(m);
      else if (m.rank === "+" || m.rank === "voice") buckets.voice.push(m);
      else buckets.regular.push(m);
    }

    for (const group of RANK_GROUPS) {
      const items = buckets[group.key];
      if (items.length === 0) continue;

      const section = el("section", "member-group", { "aria-label": group.label });
      const heading = el("h3", "member-group-title");
      heading.textContent = `${group.label} — ${items.length}`;
      section.appendChild(heading);

      const ul = el("ul", "member-list", { role: "list" });
      for (const member of items) {
        const li = el("li", `member-item${member.away ? " is-away" : ""}`, { role: "listitem" });
        const btn = el("button", "member-btn", {
          type: "button",
          "aria-label": `${group.prefix}${member.nick}${member.away ? " (nieobecny)" : ""}`,
        });

        const dot = el("span", `status-dot ${member.away ? "status-away" : "status-online"}`, {
          "aria-hidden": "true",
        });
        btn.appendChild(dot);

        const nick = el("span", "member-nick");
        nick.textContent = `${group.prefix}${member.nick}`;
        btn.appendChild(nick);

        btn.addEventListener("click", () => {
          emit("open_dm", { server_id: state.activeServerId, nick: member.nick });
        });

        li.appendChild(btn);
        ul.appendChild(li);
      }

      section.appendChild(ul);
      container.appendChild(section);
    }
  }

  function renderSearchResults() {
    const list = els.searchResults;
    if (!list) return;
    list.replaceChildren();

    for (const item of state.searchResults) {
      const li = el("li", "search-result-item", { role: "listitem" });
      const btn = el("button", "search-result-btn", {
        type: "button",
        "aria-label": `Przejdź do wiadomości od ${item.nick}`,
      });

      const meta = el("div", "search-result-meta");
      const nick = el("span", "search-result-nick");
      nick.textContent = item.nick || "";
      const time = el("span", "search-result-time");
      time.textContent = item.time || "";
      meta.appendChild(nick);
      meta.appendChild(time);

      const text = el("div", "search-result-text");
      text.textContent = item.text || "";

      btn.appendChild(meta);
      btn.appendChild(text);
      btn.addEventListener("click", () => {
        emit("jump_to_message", { message_id: item.id });
      });

      li.appendChild(btn);
      list.appendChild(li);
    }
  }

  function renderThread() {
    if (!els.threadHeader || !els.threadMessages) return;
    els.threadMessages.replaceChildren();

    if (!state.thread) {
      els.threadHeader.hidden = true;
      els.threadHeader.textContent = "";
      return;
    }

    els.threadHeader.hidden = false;
    els.threadHeader.textContent = `Wątek: ${state.thread.rootNick || ""} — ${state.thread.rootText || ""}`;

    for (const msg of state.thread.messages || []) {
      const row = el("article", "thread-message");
      const author = el("span", "thread-message-nick");
      author.textContent = msg.nick || "";
      const body = el("p", "thread-message-text");
      body.textContent = msg.text || "";
      row.appendChild(author);
      row.appendChild(body);
      els.threadMessages.appendChild(row);
    }
  }

  function selectTab(tabName, focusInput = false) {
    state.activeTab = tabName;
    const tabs = [
      { name: "members", tab: els.tabMembers, panel: els.panelMembers },
      { name: "search", tab: els.tabSearch, panel: els.panelSearch },
      { name: "thread", tab: els.tabThread, panel: els.panelThread },
    ];
    for (const t of tabs) {
      if (!t.tab || !t.panel) continue;
      const selected = t.name === tabName;
      t.tab.setAttribute("aria-selected", selected ? "true" : "false");
      t.tab.setAttribute("tabindex", selected ? "0" : "-1");
      t.panel.hidden = !selected;
    }
    if (focusInput && tabName === "search" && els.searchInput) {
      els.searchInput.focus();
    }
  }

  function updateBackdrop() {
    if (!els.backdrop) return;
    const show = isNarrow() && (!state.sidebarCollapsed || !state.contextCollapsed);
    els.backdrop.hidden = !show;
  }

  function setSidebarCollapsed(collapsed) {
    state.sidebarCollapsed = collapsed;
    els.sidebar?.classList.toggle("is-collapsed", collapsed);
    if (els.btnCollapseSidebar) {
      els.btnCollapseSidebar.setAttribute("aria-expanded", collapsed ? "false" : "true");
    }
    if (els.btnExpandSidebar) {
      els.btnExpandSidebar.hidden = !collapsed;
      els.btnExpandSidebar.setAttribute("aria-expanded", collapsed ? "false" : "true");
    }
    updateBackdrop();
    emit("layout_changed", { sidebar_collapsed: collapsed, context_collapsed: state.contextCollapsed });
  }

  function setContextCollapsed(collapsed) {
    state.contextCollapsed = collapsed;
    els.contextPanel?.classList.toggle("is-collapsed", collapsed);
    if (els.btnToggleMembers) {
      els.btnToggleMembers.setAttribute("aria-expanded", collapsed ? "false" : "true");
    }
    updateBackdrop();
    emit("layout_changed", { sidebar_collapsed: state.sidebarCollapsed, context_collapsed: collapsed });
  }

  function trapFocus(container, event) {
    if (!isNarrow() || event.key !== "Tab" || !container) return;
    const focusables = container.querySelectorAll(
      'button:not([disabled]):not([hidden]), input:not([disabled]), textarea:not([disabled]), [tabindex="0"]'
    );
    if (focusables.length === 0) return;
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  }

  function bindEvents() {
    els.btnAddServer?.addEventListener("click", () => emit("open_add_server"));
    els.btnOpenSettings?.addEventListener("click", () => emit("open_settings"));

    els.btnCollapseSidebar?.addEventListener("click", () => setSidebarCollapsed(true));
    els.btnExpandSidebar?.addEventListener("click", () => setSidebarCollapsed(false));

    els.btnToggleMembers?.addEventListener("click", () => {
      setContextCollapsed(!state.contextCollapsed);
    });
    els.btnCloseContext?.addEventListener("click", () => setContextCollapsed(true));

    els.btnToggleSearch?.addEventListener("click", () => {
      setContextCollapsed(false);
      selectTab("search", true);
    });

    els.filterInput?.addEventListener("input", (e) => {
      state.filterText = e.target.value;
      renderSidebar();
    });

    els.searchInput?.addEventListener("input", (e) => {
      emit("channel_search", { channel_id: state.activeChannelId, query: e.target.value });
    });

    els.backdrop?.addEventListener("click", () => {
      setSidebarCollapsed(true);
      setContextCollapsed(true);
    });

    for (const toggle of document.querySelectorAll(".sidebar-section-toggle")) {
      toggle.addEventListener("click", () => {
        const expanded = toggle.getAttribute("aria-expanded") === "true";
        const targetId = toggle.getAttribute("aria-controls");
        const target = targetId ? document.getElementById(targetId) : null;
        toggle.setAttribute("aria-expanded", expanded ? "false" : "true");
        if (target) target.hidden = expanded;
      });
    }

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
        }
      });
    });

    els.sidebar?.addEventListener("keydown", (e) => trapFocus(els.sidebar, e));
    els.contextPanel?.addEventListener("keydown", (e) => trapFocus(els.contextPanel, e));

    document.addEventListener("keydown", (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
        e.preventDefault();
        setContextCollapsed(false);
        selectTab("search", true);
      } else if (e.key === "Escape" && isNarrow()) {
        if (!state.contextCollapsed) setContextCollapsed(true);
        else if (!state.sidebarCollapsed) setSidebarCollapsed(true);
      }
    });

    window.addEventListener("resize", updateBackdrop);
  }

  function init() {
    els.announcer = document.getElementById("live-announcer");
    els.serverList = document.getElementById("server-list");
    els.sidebar = document.getElementById("sidebar");
    els.serverName = document.getElementById("sidebar-server-name");
    els.connectionStatus = document.getElementById("sidebar-connection-status");
    els.filterInput = document.getElementById("sidebar-filter-input");
    els.listFavorites = document.getElementById("list-favorites");
    els.listChannels = document.getElementById("list-channels");
    els.listDms = document.getElementById("list-dms");
    els.btnAddServer = document.getElementById("btn-add-server");
    els.btnOpenSettings = document.getElementById("btn-open-settings");
    els.btnCollapseSidebar = document.getElementById("btn-collapse-sidebar");
    els.btnExpandSidebar = document.getElementById("btn-expand-sidebar");
    els.btnToggleSearch = document.getElementById("btn-toggle-search");
    els.btnToggleMembers = document.getElementById("btn-toggle-members");
    els.contextPanel = document.getElementById("context-panel");
    els.btnCloseContext = document.getElementById("btn-close-context");
    els.tabMembers = document.getElementById("tab-members");
    els.tabSearch = document.getElementById("tab-search");
    els.tabThread = document.getElementById("tab-thread");
    els.panelMembers = document.getElementById("panel-members");
    els.panelSearch = document.getElementById("panel-search");
    els.panelThread = document.getElementById("panel-thread");
    els.membersGroups = document.getElementById("members-groups");
    els.searchInput = document.getElementById("channel-search-input");
    els.searchResults = document.getElementById("search-results-list");
    els.threadHeader = document.getElementById("thread-header");
    els.threadMessages = document.getElementById("thread-messages");
    els.backdrop = document.getElementById("drawer-backdrop");

    bindEvents();
    renderServers();
    renderSidebar();
    renderMembers();
  }

  window.zircLayout = {
    setServers(servers, activeServerId, activeChannelId) {
      state.servers = Array.isArray(servers) ? servers : [];
      if (activeServerId !== undefined) state.activeServerId = activeServerId;
      if (activeChannelId !== undefined) state.activeChannelId = activeChannelId;
      renderServers();
      renderSidebar();
    },
    setMembers(members) {
      state.members = Array.isArray(members) ? members : [];
      renderMembers();
    },
    setSearchResults(results) {
      state.searchResults = Array.isArray(results) ? results : [];
      renderSearchResults();
    },
    setThread(thread) {
      state.thread = thread || null;
      renderThread();
      if (thread) {
        setContextCollapsed(false);
        selectTab("thread");
      }
    },
    announce,
    selectTab,
    getState() {
      return { ...state };
    },
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
