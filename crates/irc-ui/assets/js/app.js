/**
 * zirc application bootstrap.
 *
 * Wires the isolated view modules (layout, composer, chat, onboarding,
 * shortcuts) to the native IPC bridge, routes incoming event batches, and
 * installs global keyboard shortcuts. Uses only safe DOM APIs (no HTML string
 * injection) and never touches WebView storage (opaque origin, DECISIONS D5).
 */
(function () {
  "use strict";

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }

  const MAX_VISIBLE_NOTICES = 3;
  const NOTICE_INFO_TTL_MS = 5000;
  const RECONNECT_TICK_MS = 1000;
  const ZOOM_MIN = 0.75;
  const ZOOM_MAX = 2.0;
  const ZOOM_STEP = 0.1;
  const SCROLL_BOTTOM_THRESHOLD_PX = 48;
  const DENSITY_MODES = ["cozy", "compact", "classic"];
  // contract: density-cozy density-compact density-classic
  const DENSITY_CLASSES = ["density-cozy", "density-compact", "density-classic"];
  const DEFAULT_DENSITY = "cozy";
  const NOTICE_SEVERITIES = { info: "info", warn: "warn", warning: "warn", error: "error" };
  const EMPTY_STATE_DEBOUNCE_MS = 100;
  const UI_STATE_SAVE_DEBOUNCE_MS = 600;
  const SPAN_KINDS = ["text", "url", "channel", "mention"];
  const HISTORY_PAGE_LIMIT = 50;
  const MAX_HISTORY_LIMIT = 100;
  const MAX_RECENT_SPEAKERS = 50;
  const DEFAULT_COMPOSER_BYTE_LIMIT = 400;
  // Mirrors engine.rs STATUS_CHANNEL_ID_BASE (2^48).
  const STATUS_CHANNEL_ID_BASE = 281474976710656;
  const state = {
    servers: [],
    activeServerId: null,
    activeChannelId: null,
    membersByConversation: new Map(),
    recentSpeakersByConversation: new Map(),
    topicByConversation: new Map(),
    selfNickByServer: new Map(),
    messageCounts: new Map(),
    loadingConversationKey: null,
    emptyStateTimer: null,
    emptyStateVariant: null,
    quickSwitchItems: [],
    quickSwitchController: null,
    quickSwitchPending: [],
    quickSwitchQuery: "",
    scale: 1,
    density: DEFAULT_DENSITY,
    language: "pl",
    theme: "dark",
    dnd: false,
    selfAway: false,
    resolvedTheme: "dark",
    themeMedia: null,
    chatView: null,
    onboardingMounted: false,
    onboardingDismissed: false,
    onboardingPendingProfileId: null,
    onboardingPendingServerId: null,
    onboardingShortcutsShown: false,
    snapshotReceived: false,
    searchRequestSeq: 0,
    lastSearchRequestId: null,
    lastSearchQuery: "",
    rawLogRequestSeq: 0,
    rawLogRequestId: null,
    threadRequestSeq: 0,
    openThreadRequestId: null,
    threadView: null,
    pendingJump: null,
    lastMessageIds: new Map(),
    historyHasMoreBefore: new Map(),
    historyLoading: new Map(),
    historyMode: new Map(),
    historyBuffers: new Map(),
    historyLoaded: new Set(),
    themeRefreshKey: null,
    mutedConversations: new Set(),
    headerTopicPopover: null,
    topicPopoverKey: null,
    topicPopoverTrigger: null,
    topicEditing: false,
    channelMenuTrigger: null,
    systemEventsMode: "smart-hide",
    composerConversationKey: null,
    uiStateHydrated: false,
    restoringUiState: false,
    pendingLastChannel: null,
    uiStateSaveTimer: null,
    helpPopoverCloseHandler: null,
    helpPopoverBody: null,
    helpPopoverReturnFocus: null,
    notices: [],
    noticeSeq: 0,
    noticesExpanded: false,
    noticeMoreButton: null,
    initialized: false,
  };

  function layoutApi() {
    return window.zircLayout && typeof window.zircLayout === "object"
      ? window.zircLayout
      : null;
  }

  function composerApi() {
    return window.zircComposer && typeof window.zircComposer === "object"
      ? window.zircComposer
      : null;
  }

  function onboardingApi() {
    return window.zircOnboarding && typeof window.zircOnboarding === "object"
      ? window.zircOnboarding
      : null;
  }

  function networkModalApi() {
    return window.zircNetworkModal && typeof window.zircNetworkModal === "object"
      ? window.zircNetworkModal
      : null;
  }

  function joinModalApi() {
    return window.zircJoinModal && typeof window.zircJoinModal === "object"
      ? window.zircJoinModal
      : null;
  }

  function shortcutsApi() {
    return window.zircShortcuts && typeof window.zircShortcuts === "object"
      ? window.zircShortcuts
      : null;
  }

  function settingsApi() {
    return window.zircSettings && typeof window.zircSettings === "object"
      ? window.zircSettings
      : null;
  }

  function rawLogApi() {
    return window.zircRawLog && typeof window.zircRawLog === "object"
      ? window.zircRawLog
      : null;
  }

  function handleRawLogLines(ev) {
    if (!ev || typeof ev !== "object") return;
    const api = rawLogApi();
    if (!api || typeof api.append !== "function") return;
    if (state.rawLogRequestId !== null) {
      const incoming =
        ev.request_id !== undefined && ev.request_id !== null ? String(ev.request_id) : null;
      if (incoming === null || incoming !== String(state.rawLogRequestId)) return;
    }
    const entries = Array.isArray(ev.entries) ? ev.entries : [];
    api.append(entries, ev.done !== false);
  }

  function syncSettingsSelfNicks() {
    const api = settingsApi();
    if (!api || typeof api.setSelfNicks !== "function") return;
    try {
      api.setSelfNicks(Array.from(state.selfNickByServer.values()));
    } catch (err) {
      reportError("settingsSelfNicks", err);
    }
  }

  function getLayoutState() {
    const layout = layoutApi();
    if (!layout || typeof layout.getState !== "function") return null;
    try {
      const snapshot = layout.getState();
      return snapshot && typeof snapshot === "object" ? snapshot : null;
    } catch (_err) {
      return null;
    }
  }

  function applyLayoutWidths(source) {
    if (!source || typeof source !== "object") return;
    const sidebarWidth =
      source.sidebar_width !== undefined ? source.sidebar_width : source.sidebarWidth;
    const contextWidth =
      source.context_width !== undefined ? source.context_width : source.contextWidth;
    if (sidebarWidth === undefined && contextWidth === undefined) return;
    const layout = layoutApi();
    if (!layout || typeof layout.setPanelWidths !== "function") return;
    try {
      layout.setPanelWidths({
        sidebar_width: sidebarWidth,
        context_width: contextWidth,
      });
    } catch (_err) {
      // Malformed snapshot widths must never break event routing.
    }
  }

  function emit(type, payload) {
    const detail = { type: type, payload: payload && typeof payload === "object" ? payload : {} };
    try {
      document.dispatchEvent(new CustomEvent("zirc:bridge-out", { detail: detail }));
    } catch (_err) {
      // Ignore DOM event dispatch failures; the IPC call below still matters.
    }
    if (typeof window.zircBridgeSend === "function") {
      try {
        window.zircBridgeSend(detail);
      } catch (_err) {
        // Bridge unavailable (e.g. static HTML preview); ignore.
      }
    }
  }

  function reportError(context, err) {
    let message = context;
    if (err && typeof err.message === "string" && err.message.length > 0) {
      message = context + ": " + err.message;
    } else if (err !== undefined && err !== null) {
      message = context + ": " + String(err);
    }
    emit("UiError", { message: message });
  }

  function asId(value) {
    if (typeof value === "number" && Number.isFinite(value)) return String(value);
    if (typeof value === "string" && value.trim().length > 0) return value;
    return null;
  }

  function toCount(value) {
    const num = typeof value === "number" ? value : Number.parseInt(value, 10);
    if (!Number.isFinite(num) || num <= 0) return 0;
    return Math.floor(num);
  }

  function conversationKey(serverId, channelId) {
    return String(serverId) + ":" + String(channelId);
  }

  function syncComposerByteLimit(serverId) {
    const composer = composerApi();
    if (!composer || typeof composer.setByteLimit !== "function") return;
    const sid = asId(serverId) || state.activeServerId;
    const server = sid ? findServer(sid) : null;
    const raw = server ? server.byteLimit : null;
    const limit =
      typeof raw === "number" && Number.isFinite(raw) && raw >= 1
        ? Math.floor(raw)
        : DEFAULT_COMPOSER_BYTE_LIMIT;
    composer.setByteLimit(limit);
  }

  function syncComposerConversation(serverId, channelId) {
    const composer = composerApi();
    const sid = asId(serverId);
    const cid = asId(channelId);
    syncComposerByteLimit(sid);
    const nextKey = sid && cid ? conversationKey(sid, cid) : null;
    const prevKey = state.composerConversationKey;
    if (prevKey === nextKey) return;

    if (composer) {
      if (typeof composer.setConversation === "function") {
        composer.setConversation(nextKey);
      } else if (typeof composer.clear === "function") {
        composer.clear();
      }
      if (typeof composer.setReply === "function") {
        // Changing conversations always clears the pending reply target.
        composer.setReply(null);
      }
    }

    state.composerConversationKey = nextKey;
    if (prevKey) {
      let saved = "";
      if (composer && typeof composer.getDraft === "function") {
        const draft = composer.getDraft(prevKey);
        saved = typeof draft === "string" ? draft : "";
      }
      if (state.uiStateHydrated && !state.restoringUiState) {
        emit("draft_changed", { conversation: prevKey, text: saved });
      }
    }
  }

  function buildUiStatePayload() {
    const layoutState = getLayoutState();
    const active = activeIds();
    const payload = {
      sidebar_collapsed: Boolean(layoutState && layoutState.sidebarCollapsed),
      context_collapsed: Boolean(layoutState && layoutState.contextCollapsed),
      collapsed_sections:
        layoutState && Array.isArray(layoutState.collapsedSections)
          ? layoutState.collapsedSections.slice()
          : [],
      rail_order:
        layoutState && Array.isArray(layoutState.railOrder)
          ? layoutState.railOrder.slice()
          : [],
      last_channel:
        active.serverId && active.channelId
          ? { server_id: active.serverId, channel_id: active.channelId }
          : state.pendingLastChannel
            ? {
                server_id: state.pendingLastChannel.server_id,
                channel_id: state.pendingLastChannel.channel_id,
              }
            : null,
    };
    if (layoutState) {
      const sidebarWidth =
        layoutState.sidebar_width !== undefined
          ? layoutState.sidebar_width
          : layoutState.sidebarWidth;
      const contextWidth =
        layoutState.context_width !== undefined
          ? layoutState.context_width
          : layoutState.contextWidth;
      if (sidebarWidth !== undefined && sidebarWidth !== null) {
        payload.sidebar_width = sidebarWidth;
      }
      if (contextWidth !== undefined && contextWidth !== null) {
        payload.context_width = contextWidth;
      }
    }
    return payload;
  }

  function emitUiStateNow() {
    if (state.uiStateSaveTimer !== null) {
      clearTimeout(state.uiStateSaveTimer);
      state.uiStateSaveTimer = null;
    }
    if (!state.uiStateHydrated || state.restoringUiState) return;
    emit("save_ui_state", buildUiStatePayload());
  }

  function scheduleUiStateSync(delay) {
    if (!state.uiStateHydrated || state.restoringUiState) return;
    if (state.uiStateSaveTimer !== null) clearTimeout(state.uiStateSaveTimer);
    const wait =
      typeof delay === "number" && Number.isFinite(delay) && delay >= 0
        ? delay
        : UI_STATE_SAVE_DEBOUNCE_MS;
    state.uiStateSaveTimer = setTimeout(function () {
      state.uiStateSaveTimer = null;
      if (!state.uiStateHydrated || state.restoringUiState) return;
      emit("save_ui_state", buildUiStatePayload());
    }, wait);
  }

  function parsePersistedLastChannel(raw) {
    if (!raw) return null;
    let serverId = null;
    let channelId = null;
    if (Array.isArray(raw) && raw.length >= 2) {
      serverId = asId(raw[0]);
      channelId = asId(raw[1]);
    } else if (typeof raw === "object") {
      serverId = asId(raw.server_id !== undefined ? raw.server_id : raw.serverId);
      channelId = asId(raw.channel_id !== undefined ? raw.channel_id : raw.channelId);
    }
    if (!serverId || !channelId) return null;
    if (!/^[0-9]+$/.test(serverId) || !/^[0-9]+$/.test(channelId)) return null;
    return { server_id: serverId, channel_id: channelId };
  }

  function tryRestorePendingLastChannel(triggerServerId, channelListKnown) {
    const pending = state.pendingLastChannel;
    if (!pending) return false;
    const sid = asId(pending.server_id);
    const cid = asId(pending.channel_id);
    if (!sid || !cid) {
      state.pendingLastChannel = null;
      return false;
    }
    if (
      triggerServerId !== undefined &&
      triggerServerId !== null &&
      asId(triggerServerId) !== sid
    ) {
      return false;
    }
    const server = findServer(sid);
    if (!server) {
      state.pendingLastChannel = null;
      return false;
    }
    if (state.restoringUiState && state.activeServerId !== sid) {
      // Rail highlights the last active network even while disconnected;
      // the chat stays empty until the network is connected.
      state.activeServerId = sid;
      state.activeChannelId = null;
      refreshLayoutServers();
      renderChatHeader();
      scheduleEmptyStateUpdate();
    }
    if (server.status !== "connected") return false;
    const channel = findChannel(server, cid);
    if (!channel) {
      // Wait for the channel list after registration; only a completed channel
      // list proves the saved channel is gone.
      if (channelListKnown === true) {
        state.pendingLastChannel = null;
        if (state.activeServerId === sid && state.activeChannelId === cid) {
          state.activeChannelId = null;
          refreshLayoutServers();
          syncComposerConversation(sid, null);
          renderChatHeader();
          scheduleEmptyStateUpdate();
        }
      }
      return false;
    }
    state.pendingLastChannel = null;
    state.activeServerId = sid;
    state.activeChannelId = cid;
    state.pendingJump = null;
    const layout = layoutApi();
    if (layout && typeof layout.setServers === "function") {
      layout.setServers(state.servers, state.activeServerId, state.activeChannelId);
    }
    syncComposerConversation(sid, cid);
    refreshActiveMembers();
    renderChatHeader();
    scheduleEmptyStateUpdate();
    const key = conversationKey(sid, cid);
    if (!state.historyLoaded.has(key) && !isHistoryLoading(key)) {
      requestHistoryForConversation(sid, cid, "replace");
    }
    if (!state.restoringUiState) {
      emit("select_channel", { server_id: sid, channel_id: cid });
      scheduleUiStateSync();
    }
    return true;
  }

  function handleUiStateSnapshot(ev) {
    if (!ev || typeof ev !== "object") return;
    state.restoringUiState = true;
    const composer = composerApi();
    if (composer && typeof composer.setSuppressDraftEmit === "function") {
      composer.setSuppressDraftEmit(true);
    }
    try {
      const layout = layoutApi();
      if (layout && typeof layout.applyPersistedState === "function") {
        layout.applyPersistedState({
          sidebar_width: ev.sidebar_width,
          context_width: ev.context_width,
          sidebar_collapsed: ev.sidebar_collapsed,
          context_collapsed: ev.context_collapsed,
          collapsed_sections: ev.collapsed_sections,
          rail_order: ev.rail_order,
        });
      } else {
        applyLayoutWidths(ev);
      }
      if (composer && typeof composer.importDrafts === "function") {
        composer.importDrafts(ev.drafts && typeof ev.drafts === "object" ? ev.drafts : {});
      }
      const last = parsePersistedLastChannel(ev.last_channel);
      state.pendingLastChannel = last;
      if (last) {
        const sid = asId(last.server_id);
        if (sid && findServer(sid)) {
          state.activeServerId = sid;
          state.activeChannelId = null;
          refreshLayoutServers();
        }
      }
      const active = activeIds();
      syncComposerConversation(active.serverId, active.channelId);
      if (state.pendingLastChannel) {
        tryRestorePendingLastChannel(null);
      }
      renderChatHeader();
      scheduleEmptyStateUpdate();
    } finally {
      if (composer && typeof composer.setSuppressDraftEmit === "function") {
        composer.setSuppressDraftEmit(false);
      }
      state.restoringUiState = false;
      state.uiStateHydrated = true;
    }
  }

  function activeIds() {
    const layoutState = getLayoutState();
    const serverId =
      state.activeServerId !== null
        ? state.activeServerId
        : layoutState
          ? asId(layoutState.activeServerId)
          : null;
    const channelId =
      state.activeChannelId !== null
        ? state.activeChannelId
        : layoutState
          ? asId(layoutState.activeChannelId)
          : null;
    return { serverId: serverId, channelId: channelId };
  }

  function isActiveConversation(serverId, channelId) {
    if (!channelId) return false;
    const active = activeIds();
    if (!active.channelId || active.channelId !== channelId) return false;
    if (active.serverId && serverId && active.serverId !== serverId) return false;
    return true;
  }

  function isHistoryLoading(key) {
    return key ? state.historyLoading.get(key) === true : false;
  }

  function setHistoryLoading(key, loading) {
    if (!key) return;
    if (loading) state.historyLoading.set(key, true);
    else state.historyLoading.delete(key);
  }

  function clearUnreadSeparatorForActive() {
    const view = state.chatView;
    if (view && typeof view.clearUnreadSeparator === "function") {
      try {
        view.clearUnreadSeparator();
      } catch (err) {
        reportError("clearUnreadSeparator", err);
      }
    }
  }

  function handleJumpToBottom() {
    const active = activeIds();
    if (active.serverId && active.channelId) {
      markConversationRead(active.serverId, active.channelId, false);
    }
    clearUnreadSeparatorForActive();
  }

  function jumpActiveConversationToBottom() {
    const view = state.chatView;
    if (view && typeof view.jumpToBottom === "function") {
      try {
        view.jumpToBottom({ smooth: true });
        return;
      } catch (err) {
        reportError("jumpToBottom", err);
      }
    }
    const scroller = document.getElementById("timeline-viewport");
    if (scroller) scroller.scrollTop = scroller.scrollHeight;
    if (view && typeof view.resetJumpButton === "function") {
      try {
        view.resetJumpButton();
      } catch (err) {
        reportError("resetJumpButton", err);
      }
    }
    handleJumpToBottom();
  }

  function requestHistoryForConversation(serverId, channelId, mode) {
    const sid = asId(serverId);
    const cid = asId(channelId);
    if (!sid || !cid) return false;
    const key = conversationKey(sid, cid);
    if (isHistoryLoading(key)) return false;
    state.pendingJump = null;
    const resolvedMode = mode === "prepend" ? "prepend" : "replace";
    state.historyMode.set(key, resolvedMode);
    setHistoryLoading(key, true);
    if (resolvedMode === "replace") {
      state.historyBuffers.set(key, []);
    }
    const view = state.chatView;
    if (view && isActiveConversation(sid, cid)) {
      if (typeof view.resetHistoryState === "function") {
        try {
          view.resetHistoryState({ hasMoreBefore: true });
        } catch (err) {
          reportError("resetHistoryState", err);
        }
      }
      if (typeof view.setHistoryLoading === "function") {
        view.setHistoryLoading(true);
      }
    }
    if (!(state.messageCounts.get(key) > 0)) {
      state.loadingConversationKey = key;
    }
    emit("jump_to_message", {
      server_id: sid,
      channel_id: cid,
      limit: HISTORY_PAGE_LIMIT,
    });
    scheduleEmptyStateUpdate();
    return true;
  }

  function recomputeServerAggregates(server) {
    let unread = 0;
    let mentions = 0;
    const channels = Array.isArray(server.channels) ? server.channels : [];
    for (const ch of channels) {
      unread += ch.unread || 0;
      mentions += ch.mentions || 0;
    }
    server.unread = unread;
    server.mentions = mentions;
  }

  function findServer(serverId) {
    return state.servers.find((srv) => srv.id === serverId) || null;
  }

  function ensureServer(serverId) {
    let server = findServer(serverId);
    if (!server) {
      server = {
        id: serverId,
        name: serverId,
        status: "disconnected",
        unread: 0,
        mentions: 0,
        channels: [],
        tls: false,
        tlsEnabled: false,
        rttMs: null,
        accentColor: null,
        accentFg: null,
        byteLimit: null,
      };
      state.servers.push(server);
    }
    return server;
  }

  function findChannel(server, channelId) {
    if (!server || !Array.isArray(server.channels)) return null;
    return server.channels.find((ch) => ch.id === channelId) || null;
  }

  function normalizeModes(raw) {
    if (typeof raw === "string") {
      return raw.replace(/[^A-Za-z]/g, "");
    }
    if (Array.isArray(raw)) {
      let out = "";
      for (const item of raw) {
        if (typeof item === "string" && item.length > 0) {
          out += item.charAt(0);
        }
      }
      return out;
    }
    return "";
  }

  function isStatusChannel(channel) {
    if (!channel || typeof channel !== "object") return false;
    if (channel.kind === "status" || channel.status === true) return true;
    const numericId = Number(channel.id);
    return Number.isFinite(numericId) && numericId >= STATUS_CHANNEL_ID_BASE;
  }

  function normalizeChannel(raw, index, serverId) {
    const id = asId(raw.id) || asId(raw.channel_id) || String(index + 1);
    const status =
      raw.kind === "status" ||
      raw.status === true ||
      Number(id) >= STATUS_CHANNEL_ID_BASE;
    const isDirect =
      !status && (raw.is_direct === true || raw.kind === "dm" || raw.isDm === true);
    const mutableKey =
      serverId !== undefined && serverId !== null ? conversationKey(serverId, id) : null;
    const muted =
      raw.is_muted === true ||
      raw.muted === true ||
      raw.isMuted === true ||
      Boolean(mutableKey && state.mutedConversations.has(mutableKey));
    const memberCountRaw =
      raw.member_count !== undefined ? raw.member_count : raw.memberCount;
    return {
      id: id,
      name: typeof raw.name === "string" ? raw.name : id,
      kind: status ? "status" : isDirect ? "dm" : "channel",
      status: status,
      favorite:
        raw.is_favorite === true || raw.favorite === true || raw.isFavorite === true,
      muted: muted,
      away: raw.is_away === true || raw.away === true || raw.isAway === true,
      unread: toCount(raw.unread_count !== undefined ? raw.unread_count : raw.unread),
      mentions: toCount(raw.mention_count !== undefined ? raw.mention_count : raw.mentions),
      memberCount: toCount(memberCountRaw),
      modes: normalizeModes(raw.modes),
    };
  }

  function windowIsActive() {
    if (typeof document.hasFocus === "function") {
      try {
        if (!document.hasFocus()) return false;
      } catch (_err) {
        return false;
      }
    }
    if (typeof document.visibilityState === "string" && document.visibilityState === "hidden") {
      return false;
    }
    return true;
  }

  function clearChannelUnread(serverId, channelId) {
    const server = serverId ? findServer(serverId) : null;
    const channel = server ? findChannel(server, channelId) : null;
    if (!server || !channel) return false;
    if (channel.unread === 0 && channel.mentions === 0) return false;
    channel.unread = 0;
    channel.mentions = 0;
    recomputeServerAggregates(server);
    refreshLayoutServers();
    return true;
  }

  function markConversationRead(serverId, channelId, requireKnownId) {
    const sid = asId(serverId);
    const cid = asId(channelId);
    if (!sid || !cid) return false;
    if (!windowIsActive()) return false;
    const key = conversationKey(sid, cid);
    const lastId = state.lastMessageIds.get(key);
    const hasLast = lastId !== undefined && lastId !== null && String(lastId).length > 0;
    if (requireKnownId && !hasLast) return false;
    emit("mark_read", {
      server_id: sid,
      channel_id: cid,
      up_to: hasLast ? lastId : 0,
    });
    clearChannelUnread(sid, cid);
    if (isActiveConversation(sid, cid)) clearUnreadSeparatorForActive();
    return true;
  }

  function markChannelRead(serverId, channelId) {
    const active = activeIds();
    const sid = asId(serverId) || active.serverId;
    const cid = asId(channelId) || active.channelId;
    if (!sid || !cid) return false;
    const key = conversationKey(sid, cid);
    const lastId = state.lastMessageIds.get(key);
    const hasLast = lastId !== undefined && lastId !== null && String(lastId).length > 0;
    emit("mark_read", {
      server_id: sid,
      channel_id: cid,
      up_to: hasLast ? lastId : 0,
    });
    clearChannelUnread(sid, cid);
    if (isActiveConversation(sid, cid)) clearUnreadSeparatorForActive();
    return true;
  }

  function maybeMarkActiveChannelRead() {
    const active = activeIds();
    if (!active.serverId || !active.channelId) return false;
    return markConversationRead(active.serverId, active.channelId, true);
  }

  function mapConnectionState(connection) {
    const name =
      connection && typeof connection === "object" && typeof connection.state === "string"
        ? connection.state
        : "";
    if (name === "registered") return "connected";
    if (name === "reconnecting") return "reconnecting";
    if (name === "connecting" || name === "negotiating") {
      return "connecting";
    }
    if (name === "disconnected") {
      const reason = connection && connection.reason;
      const reasonType = reason && typeof reason.type === "string" ? reason.type : "";
      if (reasonType && reasonType !== "user_requested") return "error";
      return "disconnected";
    }
    if (name === "error" || name === "failed") return "error";
    return "disconnected";
  }

  function updateSelfPresence(nick, online) {
    const nickEl = document.getElementById("self-nick");
    if (nickEl && typeof nick === "string" && nick.length > 0) {
      nickEl.textContent = nick;
    }
    const dot = document.getElementById("self-status-dot");
    if (dot) {
      const awayCls = online && state.selfAway ? " is-away" : "";
      dot.className = "zirc-status-dot " + (online ? "is-online" : "is-offline") + awayCls;
    }
  }

  function refreshLayoutServers() {
    const layout = layoutApi();
    if (!layout || typeof layout.setServers !== "function") return;
    layout.setServers(state.servers, state.activeServerId, state.activeChannelId);
  }

  function refreshComposerChannels() {
    const composer = composerApi();
    if (!composer || typeof composer.setAutocompleteSources !== "function") return;
    const seen = new Set();
    const channels = [];
    for (const server of state.servers) {
      for (const ch of server.channels || []) {
        if (ch.kind !== "dm" && typeof ch.name === "string" && ch.name.length > 0) {
          const key = ch.name.toLowerCase();
          if (seen.has(key)) continue;
          seen.add(key);
          channels.push(ch.name);
        }
      }
    }
    channels.sort(function (a, b) {
      const al = a.toLowerCase();
      const bl = b.toLowerCase();
      if (al === bl) return 0;
      return al < bl ? -1 : 1;
    });
    composer.setAutocompleteSources({ channels: channels });
  }

  function refreshComposerNicks() {
    const composer = composerApi();
    if (!composer || typeof composer.setAutocompleteSources !== "function") return;
    const active = activeIds();
    let members = [];
    let recent = [];
    if (active.serverId !== null && active.channelId !== null) {
      const key = conversationKey(active.serverId, active.channelId);
      members = state.membersByConversation.get(key) || [];
      const stored = state.recentSpeakersByConversation.get(key);
      recent = Array.isArray(stored) ? stored.slice() : [];
    }
    const seen = new Set();
    const nicks = [];
    for (const member of members) {
      if (!member || typeof member.nick !== "string" || member.nick.length === 0) continue;
      const lookup = member.nick.toLowerCase();
      if (seen.has(lookup)) continue;
      seen.add(lookup);
      nicks.push(member.nick);
    }
    nicks.sort(function (a, b) {
      const al = a.toLowerCase();
      const bl = b.toLowerCase();
      if (al === bl) return 0;
      return al < bl ? -1 : 1;
    });
    composer.setAutocompleteSources({ nicks: nicks, recentNicks: recent });
  }

  function refreshComposerRecent() {
    const composer = composerApi();
    if (!composer || typeof composer.setAutocompleteSources !== "function") return;
    const active = activeIds();
    let recent = [];
    if (active.serverId !== null && active.channelId !== null) {
      const stored = state.recentSpeakersByConversation.get(
        conversationKey(active.serverId, active.channelId)
      );
      recent = Array.isArray(stored) ? stored.slice() : [];
    }
    composer.setAutocompleteSources({ recentNicks: recent });
  }

  function refreshActiveMembers() {
    const active = activeIds();
    const layout = layoutApi();
    let members = [];
    if (active.serverId !== null && active.channelId !== null) {
      members =
        state.membersByConversation.get(conversationKey(active.serverId, active.channelId)) || [];
    }
    if (layout && typeof layout.setMembers === "function") {
      layout.setMembers(members);
    }
    if (layout && typeof layout.setSelf === "function") {
      layout.setSelf(getSelfNick(active.serverId));
    }
    refreshComposerNicks();
  }

  function announce(message) {
    const layout = layoutApi();
    if (layout && typeof layout.announce === "function") {
      layout.announce(message);
    }
  }

  // ---------------------------------------------------------------------------
  // Channel header: title, topic popover, modes, member count, panel toggles
  // ---------------------------------------------------------------------------

  function modeDescription(mode) {
    if (mode === "m" || mode === "i" || mode === "t" || mode === "n" || mode === "s" || mode === "k" || mode === "l") {
      return t("chat.mode." + mode);
    }
    return t("chat.mode.default");
  }

  function modeTokens(modes) {
    if (typeof modes !== "string") return [];
    const tokens = [];
    for (const ch of modes) {
      if (/[A-Za-z]/.test(ch)) tokens.push("+" + ch);
    }
    return tokens;
  }

  function modeSummaryLabel(modes) {
    const tokens = modeTokens(modes);
    if (tokens.length === 0) {
      return t("chat.modes_none");
    }
    const parts = [];
    for (const token of tokens) {
      parts.push(token + " (" + modeDescription(token.charAt(1)) + ")");
    }
    return t("chat.modes_list", { modes: parts.join(", ") });
  }

  function getActiveConversation() {
    const active = activeIds();
    if (!active.serverId || !active.channelId) return null;
    const server = findServer(active.serverId);
    const channel = server ? findChannel(server, active.channelId) : null;
    if (!server || !channel) return null;
    return {
      server: server,
      channel: channel,
      serverId: active.serverId,
      channelId: active.channelId,
      key: conversationKey(active.serverId, active.channelId),
    };
  }

  function getSelfNick(serverId) {
    if (serverId && state.selfNickByServer.has(serverId)) {
      const stored = state.selfNickByServer.get(serverId);
      if (typeof stored === "string" && stored.length > 0) return stored;
    }
    const node = document.getElementById("self-nick");
    const text = node && typeof node.textContent === "string" ? node.textContent.trim() : "";
    return text && text !== "\u2014" ? text : "";
  }

  function getTopicEntry(key) {
    const entry = state.topicByConversation.get(key);
    if (!entry || typeof entry !== "object") return null;
    return entry;
  }

  function canEditTopic(info) {
    if (!info || !info.channel || info.channel.kind !== "channel") return false;
    if (isStatusChannel(info.channel)) return false;
    const selfNick = getSelfNick(info.serverId);
    if (!selfNick) return false;
    const members = state.membersByConversation.get(info.key) || [];
    const wanted = selfNick.toLowerCase();
    for (const member of members) {
      if (!member || typeof member.nick !== "string") continue;
      if (member.nick.toLowerCase() !== wanted) continue;
      return member.rank === "~" || member.rank === "&" || member.rank === "@";
    }
    return false;
  }

  function emptyTopicHint(authorized) {
    return authorized ? t("chat.topic_empty_editable") : t("chat.topic_empty");
  }

  function syncHeaderToggleStates() {
    const layoutState = getLayoutState();
    const expanded = layoutState
      ? layoutState.contextCollapsed
        ? "false"
        : "true"
      : "true";
    for (const id of ["btn-toggle-search", "btn-toggle-members", "btn-toggle-thread"]) {
      const node = document.getElementById(id);
      if (node) node.setAttribute("aria-expanded", expanded);
    }
  }

  function renderChatHeader() {
    const titleEl = document.getElementById("chat-channel-title");
    if (!titleEl) return;
    const topicEl = document.getElementById("chat-channel-topic");
    const modesEl = document.getElementById("chat-channel-modes");
    const countEl = document.getElementById("chat-member-count");
    const menuBtn = document.getElementById("btn-channel-menu");
    const info = getActiveConversation();

    if (!info) {
      titleEl.textContent = t("chat.select_channel_title");
      if (topicEl) {
        topicEl.hidden = true;
        topicEl.textContent = "";
        topicEl.setAttribute("aria-expanded", "false");
        topicEl.removeAttribute("title");
      }
      if (modesEl) {
        modesEl.hidden = true;
        modesEl.textContent = "";
        modesEl.removeAttribute("title");
        modesEl.setAttribute("aria-label", "");
      }
      if (countEl) {
        countEl.hidden = true;
        countEl.textContent = "";
        countEl.removeAttribute("title");
      }
      if (menuBtn) menuBtn.setAttribute("aria-disabled", "true");
      if (state.headerTopicPopover) closeTopicPopover(false);
      syncHeaderToggleStates();
      return;
    }

    const channel = info.channel;
    const status = isStatusChannel(channel);
    const isDm = !status && channel.kind === "dm";
    if (status) {
      titleEl.textContent = t("chat.status_buffer_title");
    } else {
      titleEl.textContent = channel.name || String(channel.id);
    }

    if (modesEl) {
      const tokens = status || isDm ? [] : modeTokens(channel.modes);
      if (tokens.length === 0) {
        modesEl.hidden = true;
        modesEl.textContent = "";
        modesEl.removeAttribute("title");
        modesEl.setAttribute("aria-label", "");
      } else {
        modesEl.hidden = false;
        modesEl.textContent = tokens.join(" ");
        const human = tokens
          .map(function (token) {
            return token + " " + modeDescription(token.charAt(1));
          })
          .join(", ");
        const label = t("chat.modes_aria", { modes: human });
        modesEl.setAttribute("title", label);
        modesEl.setAttribute("aria-label", label);
      }
    }

    if (countEl) {
      if (status || isDm) {
        countEl.hidden = true;
        countEl.textContent = "";
        countEl.removeAttribute("title");
      } else {
        const count = toCount(channel.memberCount);
        countEl.hidden = false;
        countEl.textContent = String(count);
        const label = t("chat.member_count_aria", { count: count });
        countEl.setAttribute("title", label);
        countEl.setAttribute("aria-label", label);
      }
    }

    if (topicEl) {
      if (status || isDm) {
        topicEl.hidden = true;
        topicEl.textContent = "";
        topicEl.setAttribute("aria-expanded", "false");
        topicEl.removeAttribute("title");
      } else {
        const authorized = canEditTopic(info);
        const topic = getTopicEntry(info.key);
        const text =
          topic && typeof topic.text === "string" && topic.text.length > 0
            ? topic.text
            : "";
        topicEl.hidden = false;
        topicEl.textContent = text.length > 0 ? text : emptyTopicHint(authorized);
        topicEl.setAttribute("aria-haspopup", "dialog");
        topicEl.setAttribute("aria-controls", "topic-popover");
        if (state.headerTopicPopover) {
          topicEl.setAttribute("aria-expanded", "true");
        } else {
          topicEl.setAttribute("aria-expanded", "false");
        }
        if (text.length > 0) {
          topicEl.setAttribute("title", text);
        } else {
          topicEl.setAttribute("title", emptyTopicHint(authorized));
        }
      }
    }

    if (menuBtn) menuBtn.removeAttribute("aria-disabled");
    syncHeaderToggleStates();
    if (state.headerTopicPopover) {
      if (status || isDm || state.topicPopoverKey !== info.key) {
        closeTopicPopover(false);
      } else if (!state.topicEditing) {
        populateTopicPopover(state.headerTopicPopover);
      }
    }
  }

  function focusableIn(container) {
    if (!container || typeof container.querySelectorAll !== "function") return [];
    const selector =
      'button:not([disabled]):not([hidden]), input:not([disabled]):not([hidden]), select:not([disabled]):not([hidden]), textarea:not([disabled]):not([hidden]), a[href], [tabindex]:not([tabindex="-1"])';
    return Array.from(container.querySelectorAll(selector)).filter(function (node) {
      if (node.hidden) return false;
      if (typeof node.closest === "function" && node.closest("[hidden]")) return false;
      return true;
    });
  }

  function focusFirstIn(container) {
    const focusables = focusableIn(container);
    if (focusables.length > 0) {
      focusables[0].focus();
      return true;
    }
    if (container && typeof container.focus === "function") {
      container.focus();
      return true;
    }
    return false;
  }

  function popoverCloseButton() {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "zirc-icon-btn";
    btn.setAttribute("aria-label", t("chat.topic_close"));
    btn.title = t("chat.topic_close");
    const icons = window.zircIcons;
    if (icons && typeof icons.icon === "function") {
      btn.appendChild(icons.icon("close", 16));
    } else {
      btn.textContent = "\u00d7";
    }
    btn.addEventListener("click", function () {
      closeTopicPopover(true);
    });
    return btn;
  }

  function submitTopicEdit(value) {
    const info = getActiveConversation();
    if (!info) return;
    const cleaned = String(value || "")
      .replace(/[\r\n]+/g, " ")
      .trim();
    const command = cleaned.length > 0 ? "/topic " + cleaned : "/topic";
    emit("send_message", {
      text: command,
      server_id: info.serverId,
      channel_id: info.channelId,
    });
    state.topicEditing = false;
    closeTopicPopover(true);
    announce(t("chat.topic_sent"));
  }

  function populateTopicPopover(pop) {
    if (!pop) return;
    const info = getActiveConversation();
    if (!info) {
      closeTopicPopover(false);
      return;
    }
    const topic = getTopicEntry(info.key);
    const authorized = canEditTopic(info);
    const hasText = Boolean(topic && typeof topic.text === "string" && topic.text.length > 0);
    pop.replaceChildren();

    const header = document.createElement("div");
    header.className = "zirc-topic-popover-header";
    const title = document.createElement("h3");
    title.className = "zirc-topic-popover-title";
    title.textContent = t("chat.topic_title");
    header.appendChild(title);
    header.appendChild(popoverCloseButton());
    pop.appendChild(header);

    if (state.topicEditing && authorized) {
      const form = document.createElement("div");
      form.className = "zirc-topic-popover-form";
      const input = document.createElement("input");
      input.type = "text";
      input.className = "zirc-input zirc-topic-popover-input";
      input.dir = "auto";
      input.maxLength = 400;
      input.value = hasText ? topic.text : "";
      input.setAttribute("aria-label", t("chat.topic_new_aria"));
      const actions = document.createElement("div");
      actions.className = "zirc-topic-popover-actions";
      const save = document.createElement("button");
      save.type = "button";
      save.className = "zirc-btn-primary";
      save.textContent = t("common.save");
      save.addEventListener("click", function () {
        submitTopicEdit(input.value);
      });
      const cancel = document.createElement("button");
      cancel.type = "button";
      cancel.className = "zirc-btn-secondary";
      cancel.textContent = t("common.cancel");
      cancel.addEventListener("click", function () {
        state.topicEditing = false;
        populateTopicPopover(pop);
        focusFirstIn(pop);
      });
      input.addEventListener("keydown", function (event) {
        if (event.key === "Enter") {
          event.preventDefault();
          submitTopicEdit(input.value);
        }
      });
      actions.appendChild(cancel);
      actions.appendChild(save);
      form.appendChild(input);
      form.appendChild(actions);
      pop.appendChild(form);
      return;
    }

    const text = document.createElement("div");
    text.className = "zirc-topic-popover-text";
    text.dir = "auto";
    if (hasText) {
      const chat = window.ZircChat;
      if (
        Array.isArray(topic.spans) &&
        topic.spans.length > 0 &&
        chat &&
        typeof chat.renderTextSpans === "function"
      ) {
        chat.renderTextSpans(text, topic.spans);
      } else {
        text.textContent = topic.text;
      }
    } else {
      text.textContent = emptyTopicHint(authorized);
    }
    pop.appendChild(text);

    if (topic && typeof topic.setBy === "string" && topic.setBy.length > 0) {
      const meta = document.createElement("div");
      meta.className = "zirc-topic-popover-meta";
      meta.textContent = t("chat.topic_set_by", { nick: topic.setBy });
      pop.appendChild(meta);
    }

    const actions = document.createElement("div");
    actions.className = "zirc-topic-popover-actions";
    if (authorized) {
      const edit = document.createElement("button");
      edit.type = "button";
      edit.className = "zirc-btn-secondary";
      edit.textContent = t("chat.topic_edit");
      edit.addEventListener("click", function () {
        state.topicEditing = true;
        populateTopicPopover(pop);
        const input = pop.querySelector(".zirc-topic-popover-input");
        if (input && typeof input.focus === "function") input.focus();
      });
      actions.appendChild(edit);
    }
    if (actions.childNodes.length > 0) {
      pop.appendChild(actions);
    }
  }

  function positionTopicPopover(pop, trigger) {
    if (!pop || !trigger || typeof trigger.getBoundingClientRect !== "function") return;
    const rect = trigger.getBoundingClientRect();
    const viewportWidth =
      typeof window.innerWidth === "number" && window.innerWidth > 0 ? window.innerWidth : 800;
    const viewportHeight =
      typeof window.innerHeight === "number" && window.innerHeight > 0 ? window.innerHeight : 600;
    const measured = typeof pop.getBoundingClientRect === "function" ? pop.getBoundingClientRect() : null;
    const width = measured && measured.width > 0 ? measured.width : 360;
    const height = measured && measured.height > 0 ? measured.height : 160;
    const margin = 8;
    let left = rect.left;
    if (left + width > viewportWidth - margin) {
      left = viewportWidth - width - margin;
    }
    if (left < margin) left = margin;
    let top = rect.bottom + 6;
    if (top + height > viewportHeight - margin) {
      top = rect.top - height - 6;
    }
    if (top < margin) top = margin;
    pop.style.left = Math.round(left) + "px";
    pop.style.top = Math.round(top) + "px";
  }

  function handleTopicPopoverKeydown(event) {
    const pop = state.headerTopicPopover;
    if (!pop || !event) return;
    if (event.key === "Escape" || event.key === "Esc") {
      event.preventDefault();
      event.stopPropagation();
      closeTopicPopover(true);
      return;
    }
    if (event.key !== "Tab") return;
    const focusables = focusableIn(pop);
    if (focusables.length === 0) {
      event.preventDefault();
      pop.focus();
      return;
    }
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    const active = document.activeElement;
    if (!pop.contains(active)) {
      event.preventDefault();
      first.focus();
      return;
    }
    if (event.shiftKey && active === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && active === last) {
      event.preventDefault();
      first.focus();
    }
  }

  function handleTopicPopoverOutside(event) {
    const pop = state.headerTopicPopover;
    if (!pop) return;
    const target = event ? event.target : null;
    if (target && pop.contains(target)) return;
    const trigger = state.topicPopoverTrigger;
    if (trigger && (target === trigger || (typeof trigger.contains === "function" && trigger.contains(target)))) {
      return;
    }
    closeTopicPopover(false);
  }

  function openTopicPopover() {
    const info = getActiveConversation();
    if (!info) return false;
    const channel = info.channel;
    if (isStatusChannel(channel) || channel.kind === "dm") return false;
    const trigger = document.getElementById("chat-channel-topic");
    if (!trigger) return false;
    if (state.headerTopicPopover) closeTopicPopover(false);

    const pop = document.createElement("div");
    pop.id = "topic-popover";
    pop.className = "zirc-topic-popover";
    pop.setAttribute("role", "dialog");
    pop.setAttribute("aria-modal", "false");
    pop.setAttribute("aria-label", t("chat.topic_title"));
    pop.tabIndex = -1;

    state.headerTopicPopover = pop;
    state.topicPopoverKey = info.key;
    state.topicPopoverTrigger = trigger;
    state.topicEditing = false;
    document.body.appendChild(pop);
    populateTopicPopover(pop);
    positionTopicPopover(pop, trigger);
    trigger.setAttribute("aria-expanded", "true");
    document.addEventListener("keydown", handleTopicPopoverKeydown, true);
    document.addEventListener("pointerdown", handleTopicPopoverOutside, true);
    focusFirstIn(pop);
    return true;
  }

  function closeTopicPopover(restoreFocus) {
    const pop = state.headerTopicPopover;
    const trigger = state.topicPopoverTrigger;
    if (pop && pop.parentNode) pop.parentNode.removeChild(pop);
    document.removeEventListener("keydown", handleTopicPopoverKeydown, true);
    document.removeEventListener("pointerdown", handleTopicPopoverOutside, true);
    state.headerTopicPopover = null;
    state.topicPopoverKey = null;
    state.topicPopoverTrigger = null;
    state.topicEditing = false;
    if (trigger) trigger.setAttribute("aria-expanded", "false");
    if (restoreFocus && trigger && typeof trigger.focus === "function") {
      try {
        trigger.focus();
      } catch (_err) {
        // Focus restoration is best-effort.
      }
    }
  }

  function channelMenuAnchor(element) {
    if (element && typeof element.getBoundingClientRect === "function") {
      return element.getBoundingClientRect();
    }
    return { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };
  }

  function channelMenuItems(info) {
    const status = isStatusChannel(info.channel);
    // i18n: TASK-10.01
    return [
      {
        label: modeSummaryLabel(info.channel.modes), // i18n: TASK-10.01
        icon: "info",
        disabled: true,
        action: function () {},
      },
      {
        label: t("chat.channel_menu.settings"),
        icon: "settings",
        disabled: true,
        action: function () {},
      },
      { separator: true },
      {
        label: t("chat.channel_menu.export"),
        icon: "external",
        action: function () {
          const commands = window.zircCommands;
          if (
            commands &&
            typeof commands.exportChannel === "function" &&
            commands.exportChannel(info.serverId, info.channelId, "txt") !== false
          ) {
            return;
          }
          emit("export_channel", {
            server_id: info.serverId,
            channel_id: info.channelId,
            format: "txt",
          });
        },
      },
      {
        label: t("chat.channel_menu.part"),
        icon: "leave",
        danger: true,
        disabled: status,
        action: function () {
          emit("part_channel", {
            server_id: info.serverId,
            channel_id: info.channelId,
          });
        },
      },
    ];
  }

  function handleChannelMenuClick() {
    const btn = document.getElementById("btn-channel-menu");
    const info = getActiveConversation();
    if (!btn || !info) return;
    const menu = window.zircContextMenu;
    if (!menu || typeof menu.open !== "function") return;
    if (
      typeof menu.isOpen === "function" &&
      menu.isOpen() &&
      state.channelMenuTrigger === btn
    ) {
      menu.close();
      state.channelMenuTrigger = null;
      return;
    }
    try {
      btn.focus();
    } catch (_err) {
      // Focus is best-effort; the menu still opens.
    }
    const opened = menu.open(channelMenuItems(info), channelMenuAnchor(btn));
    if (opened) state.channelMenuTrigger = btn;
  }

  let suppressMembersTabSelect = false;

  function contextTriggerForTab(tabName) {
    const id =
      tabName === "thread"
        ? "btn-toggle-thread"
        : tabName === "search"
          ? "btn-toggle-search"
          : "btn-toggle-members";
    return document.getElementById(id);
  }

  function ensureContextOpen(tabName) {
    const layoutState = getLayoutState();
    if (!layoutState || !layoutState.contextCollapsed) return;
    const layout = layoutApi();
    if (layout && typeof layout.setContextCollapsed === "function") {
      layout.setContextCollapsed(false, {
        trigger: contextTriggerForTab(tabName || "members"),
      });
      return;
    }
    suppressMembersTabSelect = true;
    clickElement("btn-toggle-members");
    suppressMembersTabSelect = false;
  }

  function selectPanelTab(tabName, focusInput) {
    ensureContextOpen(tabName);
    const layout = layoutApi();
    if (layout && typeof layout.selectTab === "function") {
      layout.selectTab(tabName, Boolean(focusInput));
    }
    syncHeaderToggleStates();
  }

  function bindHeaderEvents() {
    const topicBtn = document.getElementById("chat-channel-topic");
    if (topicBtn) {
      topicBtn.addEventListener("click", function () {
        if (state.headerTopicPopover) {
          closeTopicPopover(true);
        } else {
          openTopicPopover();
        }
      });
    }
    const searchBtn = document.getElementById("btn-toggle-search");
    if (searchBtn) {
      searchBtn.addEventListener("click", function () {
        syncHeaderToggleStates();
      });
    }
    const membersBtn = document.getElementById("btn-toggle-members");
    if (membersBtn) {
      membersBtn.addEventListener("click", function () {
        if (suppressMembersTabSelect) return;
        window.setTimeout(function () {
          const layoutState = getLayoutState();
          const layout = layoutApi();
          if (
            layoutState &&
            layoutState.contextCollapsed === false &&
            layout &&
            typeof layout.selectTab === "function"
          ) {
            layout.selectTab("members", false);
          }
          syncHeaderToggleStates();
        }, 0);
      });
    }
    const threadBtn = document.getElementById("btn-toggle-thread");
    if (threadBtn) {
      threadBtn.addEventListener("click", function () {
        selectPanelTab("thread", false);
      });
    }
    const menuBtn = document.getElementById("btn-channel-menu");
    if (menuBtn) {
      menuBtn.addEventListener("click", handleChannelMenuClick);
    }
  }

  // ---------------------------------------------------------------------------
  // Onboarding
  // ---------------------------------------------------------------------------

  function uniqueProfileId(name, host) {
    const raw = String(name || host || "network")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "");
    const base = raw.length > 0 ? raw.slice(0, 48) : "network";
    const used = new Set();
    for (const server of state.servers) {
      if (server && typeof server.profileId === "string" && server.profileId) {
        used.add(server.profileId);
      }
    }
    if (!used.has(base)) return base;
    let n = 2;
    while (used.has(base + "-" + n)) n += 1;
    return base + "-" + n;
  }

  function focusAfterOnboarding(completed) {
    let target = null;
    if (completed) {
      target =
        document.getElementById("composer-input") ||
        document.getElementById("btn-add-server");
    } else {
      target =
        document.getElementById("btn-empty-add-network") ||
        document.getElementById("btn-add-server") ||
        document.getElementById("btn-join-channel");
    }
    if (target && target.hidden !== true && typeof target.focus === "function") {
      try {
        target.focus();
      } catch (_err) {
        // Focus restoration is best-effort.
      }
    }
  }

  function setOnboardingConnectionError(message, title) {
    if (!state.onboardingMounted) return false;
    const onboarding = onboardingApi();
    if (!onboarding || typeof onboarding.setConnectionError !== "function") return false;
    try {
      return onboarding.setConnectionError(message, title);
    } catch (err) {
      reportError("onboarding.error", err);
      return false;
    }
  }

  function completeOnboarding() {
    if (!state.onboardingMounted) return;
    state.onboardingDismissed = true;
    state.onboardingPendingProfileId = null;
    state.onboardingPendingServerId = null;
    dismissOnboarding({ restoreFocus: true, completed: true });
    if (state.onboardingShortcutsShown) return;
    state.onboardingShortcutsShown = true;
    const onboarding = onboardingApi();
    if (onboarding && typeof onboarding.showShortcutsHint === "function") {
      try {
        onboarding.showShortcutsHint();
      } catch (err) {
        reportError("onboarding.shortcuts", err);
      }
    }
  }

  function handleOnboardingSkip() {
    state.onboardingDismissed = true;
    state.onboardingPendingProfileId = null;
    state.onboardingPendingServerId = null;
    dismissOnboarding({ restoreFocus: true, completed: false });
    scheduleEmptyStateUpdate();
  }

  function handleOnboardingComplete(result) {
    const data = result && typeof result === "object" ? result : {};
    if (data.skipped === true) {
      handleOnboardingSkip();
      return;
    }
    const nick =
      typeof data.nick === "string" && data.nick.trim().length > 0 ? data.nick.trim() : "zirc-user";
    const host = typeof data.host === "string" ? data.host.trim() : "";
    const port = Number.isInteger(data.port) && data.port >= 1 && data.port <= 65535 ? data.port : 6697;
    const tls = data.tls !== false;
    const name =
      typeof data.name === "string" && data.name.trim().length > 0
        ? data.name.trim()
        : host || "IRC";
    const profileId = uniqueProfileId(data.presetId || name, host);

    state.onboardingDismissed = false;
    state.onboardingPendingProfileId = profileId;
    state.onboardingPendingServerId = null;
    emit("save_server", {
      config: {
        id: profileId,
        name: name,
        host: host,
        port: port,
        tls: tls,
        nick: nick,
        alt_nicks: [],
        autoconnect: true,
        reconnect: true,
        perform: [],
        auto_join: [],
        encoding: "utf-8",
        byte_limit: 400,
        proxy_enabled: false,
      },
    });
  }

  function handleOnboardingServerState(serverId, stateName, stateObj) {
    if (!state.onboardingMounted) return;
    if (!state.onboardingPendingServerId || state.onboardingPendingServerId !== serverId) return;
    if (stateName === "registered") {
      completeOnboarding();
      return;
    }
    if (stateName === "disconnected") {
      const reason = stateObj && stateObj.reason;
      const reasonType = reason && typeof reason.type === "string" ? reason.type : "";
      if (reason && reasonType && reasonType !== "user_requested") {
        setOnboardingConnectionError(
          describeDisconnectReason(reason) || t("disconnect.network_error"),
          t("state.disconnected.title")
        );
      }
      return;
    }
    if (stateName === "reconnecting") {
      const detail =
        describeDisconnectReason(stateObj && stateObj.last_error) || t("state.reconnecting.title");
      setOnboardingConnectionError(detail, t("state.reconnecting.title"));
      return;
    }
    if (stateName === "connecting" || stateName === "negotiating") {
      const onboarding = onboardingApi();
      if (onboarding && typeof onboarding.clearConnectionError === "function") {
        try {
          onboarding.clearConnectionError();
        } catch (_err) {
          // Clearing the inline error is best-effort.
        }
      }
    }
  }

  function maybeMountOnboarding() {
    if (state.onboardingMounted) return;
    if (!state.snapshotReceived) return;
    if (state.onboardingDismissed) return;
    if (state.servers.length > 0) return;
    const onboarding = onboardingApi();
    if (!onboarding || typeof onboarding.mountOnboarding !== "function") return;
    const container = document.getElementById("onboarding-container");
    if (!container) return;
    state.onboardingMounted = true;
    container.hidden = false;
    onboarding.mountOnboarding(container, handleOnboardingComplete, {
      onSkip: handleOnboardingSkip,
    });
  }

  function dismissOnboarding(options) {
    if (!state.onboardingMounted) return;
    state.onboardingMounted = false;
    const onboarding = onboardingApi();
    if (onboarding && typeof onboarding.unmountOnboarding === "function") {
      try {
        onboarding.unmountOnboarding();
      } catch (err) {
        reportError("onboarding.unmount", err);
      }
    }
    const container = document.getElementById("onboarding-container");
    if (container) {
      container.replaceChildren();
      container.hidden = true;
    }
    if (options && options.restoreFocus) {
      focusAfterOnboarding(Boolean(options.completed));
    }
  }

  // ---------------------------------------------------------------------------
  // Empty state / start view variants
  // ---------------------------------------------------------------------------

  function computeEmptyVariant() {
    if (state.servers.length === 0) return "no-servers";
    const active = activeIds();
    let server = active.serverId ? findServer(active.serverId) : null;
    if (!server) server = state.servers[0] || null;
    if (!server) return "no-servers";
    const channels = Array.isArray(server.channels) ? server.channels : [];
    if (channels.length === 0) return "no-channels";
    const channelId = active.channelId;
    if (!channelId) return "no-channels";
    const key = conversationKey(server.id, channelId);
    const messageCount = state.messageCounts.get(key) || 0;
    if (messageCount > 0) return null;
    if (state.loadingConversationKey === key) return "loading-history";
    return "empty-channel";
  }

  function emptyStateCopy(variant) {
    if (variant === "no-servers") {
      return {
        title: t("empty.no_servers.title"),
        description: t("empty.no_servers.description"),
        showAdd: true,
        showJoin: false,
        showShortcuts: true,
        loading: false,
      };
    }
    if (variant === "no-channels") {
      return {
        title: t("empty.no_channels.title"),
        description: t("empty.no_channels.description"),
        showAdd: false,
        showJoin: true,
        showShortcuts: true,
        loading: false,
      };
    }
    if (variant === "loading-history") {
      return {
        title: t("empty.loading.title"),
        description: t("empty.loading.description"),
        showAdd: false,
        showJoin: false,
        showShortcuts: false,
        loading: true,
      };
    }
    return {
      title: t("empty.channel.title"),
      description: t("empty.channel.description"),
      showAdd: false,
      showJoin: false,
      showShortcuts: true,
      loading: false,
    };
  }

  function setNodeHidden(id, hidden) {
    const node = document.getElementById(id);
    if (node) node.hidden = Boolean(hidden);
  }

  function applyEmptyState() {
    const container = document.getElementById("empty-state");
    if (!container) return;
    const variant = computeEmptyVariant();
    state.emptyStateVariant = variant;
    if (!variant) {
      container.hidden = true;
      container.removeAttribute("data-variant");
      return;
    }
    const copy = emptyStateCopy(variant);
    const title = document.getElementById("empty-state-title");
    if (title) title.textContent = copy.title; // i18n: TASK-10.01
    const description = document.getElementById("empty-state-description");
    if (description) description.textContent = copy.description; // i18n: TASK-10.01
    setNodeHidden("empty-state-spinner", !copy.loading);
    setNodeHidden("empty-state-body", copy.loading);
    setNodeHidden("empty-state-actions", !copy.showAdd && !copy.showJoin);
    setNodeHidden("empty-state-shortcuts", !copy.showShortcuts);
    setNodeHidden("btn-empty-add-network", !copy.showAdd);
    setNodeHidden("btn-empty-join-channel", !copy.showJoin);
    container.setAttribute("data-variant", variant);
    container.hidden = false;
  }

  function scheduleEmptyStateUpdate() {
    if (state.emptyStateTimer !== null) clearTimeout(state.emptyStateTimer);
    state.emptyStateTimer = setTimeout(function () {
      state.emptyStateTimer = null;
      applyEmptyState();
    }, EMPTY_STATE_DEBOUNCE_MS);
  }

  function handleEmptyAddNetwork() {
    emit("open_add_server", {});
    maybeMountOnboarding();
  }

  function normalizeSystemEventsMode(mode) {
    if (typeof mode !== "string") return null;
    const normalized = mode.trim().toLowerCase();
    if (normalized === "show-all" || normalized === "all") return "show-all";
    if (normalized === "smart-hide" || normalized === "smart") return "smart-hide";
    if (normalized === "hide-all" || normalized === "hidden") return "hide-all";
    return null;
  }

  function setSystemEventsMode(mode) {
    const normalized = normalizeSystemEventsMode(mode);
    if (!normalized) return false;
    state.systemEventsMode = normalized;
    const view = state.chatView;
    if (view && typeof view.setSystemEventsMode === "function") {
      try {
        view.setSystemEventsMode(normalized);
      } catch (err) {
        reportError("systemEventsMode", err);
      }
    }
    return true;
  }

  function getSystemEventsMode() {
    return state.systemEventsMode;
  }

  function handleEmptyJoinChannel() {
    const api = joinModalApi();
    if (api && typeof api.openJoinDialog === "function") {
      api.openJoinDialog({
        serverId: state.activeServerId,
        trigger: document.activeElement,
      });
      return;
    }
    emit("open_join_dialog", { server_id: state.activeServerId });
  }

  function bindEmptyState() {
    const addBtn = document.getElementById("btn-empty-add-network");
    if (addBtn) addBtn.addEventListener("click", handleEmptyAddNetwork);
    const joinBtn = document.getElementById("btn-empty-join-channel");
    if (joinBtn) joinBtn.addEventListener("click", handleEmptyJoinChannel);
    const railJoinBtn = document.getElementById("btn-join-channel");
    if (railJoinBtn) railJoinBtn.addEventListener("click", handleEmptyJoinChannel);
  }

  // ---------------------------------------------------------------------------
  // Incoming event routing
  // ---------------------------------------------------------------------------

  function normalizeSpan(raw) {
    if (!raw || typeof raw !== "object") return null;
    const style = raw.style && typeof raw.style === "object" ? raw.style : {};
    const hasStyle = raw.style && typeof raw.style === "object";
    const span = {
      text: typeof raw.text === "string" ? raw.text : "",
      bold: hasStyle ? Boolean(style.bold) : Boolean(raw.bold),
      italic: hasStyle ? Boolean(style.italic) : Boolean(raw.italic),
      underline: hasStyle ? Boolean(style.underline) : Boolean(raw.underline),
      strikethrough: hasStyle
        ? Boolean(style.strikethrough)
        : Boolean(raw.strikethrough),
      monospace: hasStyle ? Boolean(style.monospace) : Boolean(raw.monospace),
    };
    if (typeof style.fg === "string") span.fg = style.fg;
    else if (typeof raw.fg === "string") span.fg = raw.fg;
    if (typeof style.bg === "string") span.bg = style.bg;
    else if (typeof raw.bg === "string") span.bg = raw.bg;
    const rawUrl =
      typeof raw.url === "string"
        ? raw.url
        : typeof style.url === "string"
          ? style.url
          : "";
    if (rawUrl) span.url = rawUrl;
    const rawKind =
      typeof raw.kind === "string"
        ? raw.kind.trim().toLowerCase()
        : typeof style.kind === "string"
          ? style.kind.trim().toLowerCase()
          : "";
    if (SPAN_KINDS.indexOf(rawKind) >= 0) span.kind = rawKind;
    return span;
  }

  function formatTimeLabel(timestampMs) {
    if (typeof timestampMs !== "number" || !Number.isFinite(timestampMs)) return "";
    const date = new Date(timestampMs);
    if (Number.isNaN(date.getTime())) return "";
    const hh = String(date.getHours()).padStart(2, "0");
    const mm = String(date.getMinutes()).padStart(2, "0");
    return hh + ":" + mm;
  }

  function normalizeReply(raw) {
    if (!raw || typeof raw !== "object") return null;
    return {
      author: typeof raw.author === "string" ? raw.author : typeof raw.nick === "string" ? raw.nick : "",
      preview: typeof raw.preview === "string" ? raw.preview : typeof raw.text === "string" ? raw.text : "",
    };
  }

  function normalizeReactions(raw) {
    if (!Array.isArray(raw)) return [];
    const out = [];
    for (const item of raw) {
      if (!item || typeof item !== "object" || typeof item.emoji !== "string") continue;
      out.push({
        emoji: item.emoji,
        count: toCount(item.count),
        reacted: item.reacted === true || item.reacted_by_me === true,
      });
    }
    return out;
  }

  function mapMessage(raw) {
    if (!raw || typeof raw !== "object") return null;
    const timestampMs =
      typeof raw.timestampMs === "number"
        ? raw.timestampMs
        : typeof raw.timestamp_ms === "number"
          ? raw.timestamp_ms
          : undefined;
    const author =
      typeof raw.author === "string"
        ? raw.author
        : typeof raw.sender === "string"
          ? raw.sender
          : typeof raw.sender_key === "string"
            ? raw.sender_key
            : "";

    let spans = null;
    if (Array.isArray(raw.spans)) {
      spans = [];
      for (const span of raw.spans) {
        const normalized = normalizeSpan(span);
        if (normalized) spans.push(normalized);
      }
    }

    let plainText = typeof raw.plainText === "string" ? raw.plainText : "";
    if (!plainText && typeof raw.plain_text === "string") plainText = raw.plain_text;
    if (!plainText && typeof raw.text === "string") plainText = raw.text;
    if (!plainText && spans && spans.length > 0) {
      plainText = spans.map((s) => s.text).join("");
    }

    const nickColorRaw =
      typeof raw.nick_color === "string"
        ? raw.nick_color
        : typeof raw.nickColor === "string"
          ? raw.nickColor
          : typeof raw.nick_color_hex === "string"
            ? raw.nick_color_hex
            : undefined;
    const senderPrefixRaw =
      typeof raw.sender_prefix === "string"
        ? raw.sender_prefix
        : typeof raw.senderPrefix === "string"
          ? raw.senderPrefix
          : typeof raw.prefix === "string"
            ? raw.prefix
            : undefined;
    const rawReplyRef = raw.reply_to !== undefined ? raw.reply_to : raw.replyTo;
    let replyToId = "";
    if (typeof rawReplyRef === "string") {
      replyToId = rawReplyRef;
    } else if (rawReplyRef && typeof rawReplyRef === "object" && rawReplyRef.id !== undefined && rawReplyRef.id !== null) {
      replyToId = String(rawReplyRef.id);
    }
    if (!replyToId && typeof raw.replyToId === "string") replyToId = raw.replyToId;
    const msg = {
      id: asId(raw.id) || asId(raw.msg_id) || asId(raw.server_msgid) || "",
      author: author,
      plainText: plainText,
      spans: spans,
      text: typeof raw.text === "string" ? raw.text : undefined,
      avatarDataUri:
        typeof raw.avatarDataUri === "string"
          ? raw.avatarDataUri
          : typeof raw.avatar_data_uri === "string"
            ? raw.avatar_data_uri
            : undefined,
      nickColor: nickColorRaw,
      senderPrefix: senderPrefixRaw,
      replyTo: normalizeReply(raw.replyTo),
      replyToId: replyToId,
      reactions: normalizeReactions(raw.reactions),
      // Engine decides coalescing (irc-core::coalesce); absence means false.
      coalesced: raw.coalesced === true,
    };
    // Contract: forward message kind so chat.js can style system entries (TASK-04.06).
    if (typeof raw.kind === "string") msg.kind = raw.kind;
    const systemEventRaw =
      typeof raw.system_event === "string"
        ? raw.system_event
        : typeof raw.systemEvent === "string"
          ? raw.systemEvent
          : "";
    if (systemEventRaw) msg.systemEvent = systemEventRaw.toLowerCase();
    const systemDetailRaw =
      typeof raw.system_detail === "string"
        ? raw.system_detail
        : typeof raw.systemDetail === "string"
          ? raw.systemDetail
          : "";
    if (systemDetailRaw) msg.systemDetail = systemDetailRaw;
    if (typeof timestampMs === "number") {
      msg.timestampMs = timestampMs;
      msg.timeLabel =
        typeof raw.timeLabel === "string" && raw.timeLabel.length > 0
          ? raw.timeLabel
          : formatTimeLabel(timestampMs);
    } else if (typeof raw.timeLabel === "string") {
      msg.timeLabel = raw.timeLabel;
    }
    const serverMsgId =
      typeof raw.server_msgid === "string"
        ? raw.server_msgid
        : typeof raw.serverMsgId === "string"
          ? raw.serverMsgId
          : "";
    if (serverMsgId) msg.serverMsgId = serverMsgId;
    if (typeof raw.dateSeparator === "string") msg.dateSeparator = raw.dateSeparator;
    if (typeof raw.unreadSeparator === "string") msg.unreadSeparator = raw.unreadSeparator;
    if (raw.unread_separator === true) msg.unreadSeparator = true;
    if (typeof raw.delivery === "string") {
      const delivery = raw.delivery.trim().toLowerCase();
      if (delivery === "pending" || delivery === "sent" || delivery === "failed") {
        msg.delivery = delivery;
      }
    }
    return msg;
  }

  function clearThreadView() {
    state.openThreadRequestId = null;
    state.threadView = null;
    const layout = layoutApi();
    if (layout && typeof layout.setThread === "function") {
      try {
        layout.setThread(null);
      } catch (_err) {
        // Clearing a closed thread panel is best-effort.
      }
    }
  }

  function threadReplyTarget(root) {
    if (!root || typeof root !== "object") return "";
    if (typeof root.serverMsgId === "string" && root.serverMsgId.length > 0) {
      return root.serverMsgId;
    }
    if (root.id !== undefined && root.id !== null && String(root.id).length > 0) {
      return String(root.id);
    }
    return "";
  }

  function openThreadFromMessage(message) {
    if (!message || typeof message !== "object") return false;
    const active = activeIds();
    if (!active.serverId || !active.channelId) return false;
    const msgId = asId(message.id);
    if (!msgId) return false;
    state.threadRequestSeq += 1;
    const requestId = state.threadRequestSeq;
    state.openThreadRequestId = String(requestId);
    emit("open_thread", {
      request_id: requestId,
      server_id: active.serverId,
      channel_id: active.channelId,
      msg_id: msgId,
    });
    return true;
  }

  function handleThreadLoaded(ev) {
    const requestId = asId(ev.request_id);
    if (
      state.openThreadRequestId !== null &&
      requestId &&
      requestId !== String(state.openThreadRequestId)
    ) {
      return;
    }
    const serverId = asId(ev.server_id);
    const channelId = asId(ev.channel_id);
    if (!serverId || !channelId) return;
    const rawRoot = ev.root && typeof ev.root === "object" ? ev.root : null;
    const rawReplies = Array.isArray(ev.replies) ? ev.replies : [];
    const existing = state.threadView;
    const same =
      existing &&
      String(existing.requestId) === String(requestId) &&
      String(existing.serverId) === serverId &&
      String(existing.channelId) === channelId;
    let root = same ? existing.root : null;
    if (rawRoot) {
      const mappedRoot = mapMessage(rawRoot);
      if (mappedRoot) root = mappedRoot;
    }
    const replies = same && Array.isArray(existing.replies) ? existing.replies.slice() : [];
    const seen = new Set();
    const replyKey = function (message) {
      if (!message) return "";
      const sid = typeof message.serverMsgId === "string" ? message.serverMsgId : "";
      const id = message.id !== undefined && message.id !== null ? String(message.id) : "";
      return sid ? "s:" + sid : id ? "i:" + id : "";
    };
    if (root) seen.add(replyKey(root));
    for (const message of replies) {
      const key = replyKey(message);
      if (key) seen.add(key);
    }
    for (const raw of rawReplies) {
      const message = mapMessage(raw);
      if (!message) continue;
      const key = replyKey(message);
      if (key && seen.has(key)) continue;
      if (key) seen.add(key);
      replies.push(message);
    }
    const thread = {
      requestId: requestId || (existing ? existing.requestId : null),
      serverId: serverId,
      channelId: channelId,
      root: root,
      replies: replies,
    };
    state.threadView = thread;
    const layout = layoutApi();
    if (layout && typeof layout.setThread === "function") {
      layout.setThread(thread);
    }
  }

  function maybeAppendThreadReply(serverId, channelId, message) {
    const thread = state.threadView;
    if (!thread || !thread.root || !message) return;
    if (String(thread.serverId) !== String(serverId) || String(thread.channelId) !== String(channelId)) {
      return;
    }
    const target = threadReplyTarget(thread.root);
    const replyTo = typeof message.replyToId === "string" ? message.replyToId : "";
    const rootId = thread.root.id !== undefined && thread.root.id !== null ? String(thread.root.id) : "";
    if (!replyTo || (replyTo !== target && replyTo !== rootId)) return;
    const sid = typeof message.serverMsgId === "string" ? message.serverMsgId : "";
    const id = message.id !== undefined && message.id !== null ? String(message.id) : "";
    const duplicated = (thread.replies || []).some(function (existing) {
      if (sid && existing.serverMsgId === sid) return true;
      return Boolean(id && String(existing.id) === id);
    });
    if (duplicated) return;
    thread.replies.push(message);
    const layout = layoutApi();
    if (layout && typeof layout.setThread === "function") {
      layout.setThread(thread);
    }
  }

  function handleMessageContextMenu(event) {
    const detail = event && event.detail && typeof event.detail === "object" ? event.detail : null;
    if (!detail || !detail.message) return;
    const message = detail.message;
    if (message.kind === "system") return;
    const menu = window.zircContextMenu;
    if (!menu || typeof menu.open !== "function") return;
    const anchor =
      detail.element ||
      (typeof detail.clientX === "number" && typeof detail.clientY === "number"
        ? { left: detail.clientX, top: detail.clientY }
        : null);
    const items = [];
    const targetId = threadReplyTarget(message);
    if (targetId) {
      items.push({
        label: t("chat.message.reply"),
        icon: "thread",
        action: function () {
          const composer = composerApi();
          if (composer && typeof composer.setReply === "function") {
            composer.setReply({
              id: targetId,
              nick: message.author || "",
              text: message.plainText || "",
            });
          }
        },
      });
    }
    items.push({
      label: t("chat.message.reply_thread"),
      icon: "thread",
      action: function () {
        openThreadFromMessage(message);
      },
    });
    try {
      menu.open(items, anchor);
    } catch (err) {
      reportError("message-menu", err);
    }
  }

  function handleServerStateChanged(ev) {
    const serverId = asId(ev.server_id);
    if (!serverId) return;
    const server = ensureServer(serverId);
    if (typeof ev.server_name === "string" && ev.server_name.length > 0) {
      server.name = ev.server_name;
    } else if (typeof ev.name === "string" && ev.name.length > 0 && server.name === server.id) {
      server.name = ev.name;
    }
    const stateObj = ev.state && typeof ev.state === "object" ? ev.state : null;
    const stateName = stateObj && typeof stateObj.state === "string" ? stateObj.state : "";
    server.status = mapConnectionState(ev.state);
    if (stateObj) {
      if (typeof stateObj.tls_enabled === "boolean") {
        server.tlsEnabled = stateObj.tls_enabled;
      }
      if (stateName === "reconnecting") {
        const attemptNum = Number(stateObj.attempt);
        const retryNum = Number(stateObj.next_retry_ms);
        server.reconnectAttempt =
          Number.isFinite(attemptNum) && attemptNum > 0 ? Math.floor(attemptNum) : 1;
        server.reconnectSeconds =
          Number.isFinite(retryNum) && retryNum >= 0
            ? Math.ceil(retryNum / 1000)
            : 0;
        server.reconnectReason = stateObj.last_error || null;
      } else if (stateName === "connecting" && stateObj.attempt && Number(stateObj.attempt) > 1) {
        server.reconnectAttempt = Math.floor(Number(stateObj.attempt));
        server.reconnectSeconds = null;
        server.reconnectReason = null;
      } else {
        server.reconnectAttempt = null;
        server.reconnectSeconds = null;
        server.reconnectReason = null;
      }
    }
    if (stateName === "registered") {
      if (typeof stateObj.current_nick === "string" && stateObj.current_nick.length > 0) {
        state.selfNickByServer.set(serverId, stateObj.current_nick);
        updateSelfPresence(stateObj.current_nick, true);
      } else {
        updateSelfPresence(null, true);
      }
    } else if (server.status !== "connected") {
      state.selfNickByServer.delete(serverId);
      updateSelfPresence(null, false);
    }
    syncSettingsSelfNicks();
    syncServerStateNotice(serverId, stateName, stateObj, server);
    handleOnboardingServerState(serverId, stateName, stateObj);
    refreshLayoutServers();
    renderChatHeader();
    scheduleEmptyStateUpdate();
    if (server.status === "connected" && state.pendingLastChannel) {
      tryRestorePendingLastChannel(serverId);
    }
  }

  function handleServerNetworkStatus(ev) {
    const serverId = asId(ev.server_id);
    if (!serverId) return;
    const server = ensureServer(serverId);
    if (ev.rtt_ms === null || ev.rtt_ms === undefined) {
      server.rttMs = null;
    } else {
      const rtt = typeof ev.rtt_ms === "number" ? ev.rtt_ms : Number(ev.rtt_ms);
      if (Number.isFinite(rtt) && rtt >= 0) {
        server.rttMs = Math.round(rtt);
      }
    }
    if (typeof ev.tls_enabled === "boolean") {
      server.tlsEnabled = ev.tls_enabled;
    }
    refreshLayoutServers();
  }

  function handleChannelListUpdated(ev) {
    const serverId = asId(ev.server_id);
    if (!serverId) return;
    const server = ensureServer(serverId);
    if (typeof ev.server_name === "string" && ev.server_name.length > 0) {
      server.name = ev.server_name;
    }
    const channels = Array.isArray(ev.channels) ? ev.channels : [];
    const normalized = [];
    for (let i = 0; i < channels.length; i += 1) {
      const raw = channels[i];
      if (!raw || typeof raw !== "object") continue;
      normalized.push(normalizeChannel(raw, i, serverId));
    }
    server.channels = normalized;
    recomputeServerAggregates(server);

    if (state.activeServerId === null) {
      state.activeServerId = serverId;
    }
    if (
      state.activeServerId === serverId &&
      state.activeChannelId !== null &&
      !normalized.some(function (ch) {
        return ch.id === state.activeChannelId;
      })
    ) {
      state.activeChannelId = null;
    }
    if (
      state.onboardingMounted &&
      state.onboardingPendingServerId &&
      state.onboardingPendingServerId === serverId &&
      normalized.length > 0
    ) {
      completeOnboarding();
    }
    refreshLayoutServers();
    refreshComposerChannels();
    const active = activeIds();
    syncComposerConversation(active.serverId, active.channelId);
    renderChatHeader();
    scheduleEmptyStateUpdate();
    if (active.serverId && active.channelId) {
      const key = conversationKey(active.serverId, active.channelId);
      const activeServer = findServer(active.serverId);
      const activeChannel = activeServer
        ? findChannel(activeServer, active.channelId)
        : null;
      if (
        activeChannel &&
        !state.historyLoaded.has(key) &&
        !isHistoryLoading(key)
      ) {
        requestHistoryForConversation(active.serverId, active.channelId, "replace");
      }
    }
    if (state.pendingLastChannel) {
      tryRestorePendingLastChannel(serverId, true);
    }
  }

  function handleChannelMuteChanged(ev) {
    const serverId = asId(ev.server_id);
    const channelId = asId(ev.channel_id);
    if (!serverId || !channelId) return;
    const muted = ev.muted === true;
    const key = conversationKey(serverId, channelId);
    if (muted) state.mutedConversations.add(key);
    else state.mutedConversations.delete(key);
    const server = findServer(serverId);
    const channel = server ? findChannel(server, channelId) : null;
    if (channel) {
      channel.muted = muted;
      refreshLayoutServers();
    }
  }

  function handleMessagesAppended(ev) {
    const serverId = asId(ev.server_id);
    const channelId = asId(ev.channel_id);
    const server = serverId ? findServer(serverId) : null;
    const channel = server ? findChannel(server, channelId) : null;

    const rawMessages = Array.isArray(ev.messages) ? ev.messages : [];
    const mapped = [];
    for (const raw of rawMessages) {
      const message = mapMessage(raw);
      if (message) mapped.push(message);
    }
    const key = serverId && channelId ? conversationKey(serverId, channelId) : null;

    if (key && mapped.length > 0) {
      for (const message of mapped) {
        maybeAppendThreadReply(serverId, channelId, message);
      }
      let recent = state.recentSpeakersByConversation.get(key);
      if (!Array.isArray(recent)) recent = [];
      let changed = false;
      for (const message of mapped) {
        if (!message || typeof message.author !== "string" || message.author.length === 0) {
          continue;
        }
        if (message.kind === "system") continue;
        const lookup = message.author.toLowerCase();
        let existing = -1;
        for (let i = 0; i < recent.length; i += 1) {
          if (recent[i].toLowerCase() === lookup) {
            existing = i;
            break;
          }
        }
        if (existing === 0) continue;
        if (existing > 0) recent.splice(existing, 1);
        recent.unshift(message.author);
        if (recent.length > MAX_RECENT_SPEAKERS) recent.length = MAX_RECENT_SPEAKERS;
        changed = true;
      }
      if (changed) {
        state.recentSpeakersByConversation.set(key, recent);
        if (isActiveConversation(serverId, channelId)) refreshComposerRecent();
      }
    }

    if (mapped.length > 0 && state.chatView && isActiveConversation(serverId, channelId)) {
      // Render live messages immediately for responsiveness, and while a full
      // history replacement is pending also buffer them so the replacement can
      // merge (deduplicate) them instead of dropping fresh arrivals.
      if (key && state.historyMode.get(key) === "replace" && isHistoryLoading(key)) {
        const buffer = state.historyBuffers.get(key) || [];
        for (const message of mapped) buffer.push(message);
        state.historyBuffers.set(key, buffer);
      }
      for (const message of mapped) state.chatView.appendMessage(message);
    }

    if (serverId && channelId && rawMessages.length > 0) {
      state.messageCounts.set(key, (state.messageCounts.get(key) || 0) + rawMessages.length);
      const lastMapped = mapped.length > 0 ? mapped[mapped.length - 1] : null;
      const lastRaw = rawMessages[rawMessages.length - 1];
      const lastId = lastMapped && lastMapped.id
        ? lastMapped.id
        : lastRaw && typeof lastRaw === "object"
          ? asId(lastRaw.id)
          : null;
      if (lastId) state.lastMessageIds.set(key, lastId);
      if (state.loadingConversationKey === key) state.loadingConversationKey = null;
      scheduleEmptyStateUpdate();
      if (isActiveConversation(serverId, channelId)) maybeMarkActiveChannelRead();
    }

    if (channel && !isActiveConversation(serverId, channelId)) {
      const unreadDelta = toCount(ev.unread_delta);
      const mentionDelta = toCount(ev.mention_delta);
      if (unreadDelta > 0) channel.unread += unreadDelta;
      if (mentionDelta > 0) channel.mentions += mentionDelta;
      if (server) recomputeServerAggregates(server);
      refreshLayoutServers();
      if (!state.dnd && !channel.muted && mapped.length > 0 && server) {
        const last = mapped[mapped.length - 1];
        if (last && last.kind !== "system") {
          const selfNick = state.selfNickByServer.get(server.id);
          const isSelf =
            typeof selfNick === "string" &&
            typeof last.author === "string" &&
            selfNick.toLowerCase() === last.author.toLowerCase();
          if (!isSelf) {
            const title = channel.kind === "dm" ? last.author || channel.name : channel.name;
            const text =
              typeof last.text === "string" && last.text.length > 0
                ? last.text
                : Array.isArray(last.spans)
                  ? last.spans.map((s) => (s && typeof s.text === "string" ? s.text : "")).join("")
                  : "";
            const body = last.author && channel.kind !== "dm" ? last.author + ": " + text : text;
            emit("notify", {
              channel_key: key || String(serverId) + ":" + String(channelId),
              title: title,
              body: body,
              is_mention: mentionDelta > 0,
              is_dm: channel.kind === "dm",
              is_muted: Boolean(channel.muted),
              is_self: false,
            });
          }
        }
      }
    }
  }

  function messageIdentity(message) {
    if (!message || typeof message !== "object") return null;
    const id = message.id !== undefined && message.id !== null ? String(message.id) : "";
    const serverMsgId =
      typeof message.serverMsgId === "string" && message.serverMsgId.length > 0
        ? message.serverMsgId
        : "";
    if (!id && !serverMsgId) return null;
    return { id: id, serverMsgId: serverMsgId };
  }

  function mergeHistoryMessages(historyMessages, bufferedMessages) {
    const merged = [];
    const ids = new Set();
    const serverIds = new Set();
    const push = function (message) {
      const identity = messageIdentity(message);
      if (!identity) return false;
      if (identity.id && ids.has(identity.id)) return false;
      if (identity.serverMsgId && serverIds.has(identity.serverMsgId)) return false;
      if (identity.id) ids.add(identity.id);
      if (identity.serverMsgId) serverIds.add(identity.serverMsgId);
      merged.push(message);
      return true;
    };
    for (const message of historyMessages) push(message);
    for (const message of bufferedMessages) push(message);
    return merged;
  }

  function messageIdIsNewer(candidateId, currentId) {
    if (candidateId === undefined || candidateId === null || candidateId === "") return false;
    if (currentId === undefined || currentId === null || currentId === "") return true;
    const a = String(candidateId);
    const b = String(currentId);
    if (/^[0-9]+$/.test(a) && /^[0-9]+$/.test(b)) {
      try {
        return BigInt(a) > BigInt(b);
      } catch (_err) {
        return Number(a) > Number(b);
      }
    }
    return true;
  }

  function handleHistoryWindowLoaded(ev) {
    const serverId = asId(ev.server_id);
    const channelId = asId(ev.channel_id);
    const rawMessages = Array.isArray(ev.messages) ? ev.messages : [];
    const key = serverId && channelId ? conversationKey(serverId, channelId) : null;
    const hasMoreBefore = ev.has_more_before === true;
    const readMarkerRaw =
      ev.read_marker !== undefined ? ev.read_marker : ev.readMarker;
    const readMarker =
      readMarkerRaw === null || readMarkerRaw === undefined || readMarkerRaw === ""
        ? null
        : asId(readMarkerRaw);
    const pendingMode = key ? state.historyMode.get(key) || null : null;
    const wasLoading = key ? isHistoryLoading(key) : false;
    const isThemeRefresh = Boolean(key && state.themeRefreshKey === key);
    if (isThemeRefresh) state.themeRefreshKey = null;
    const mapped = [];
    for (const raw of rawMessages) {
      const message = mapMessage(raw);
      if (message) mapped.push(message);
    }
    const buffered = key ? state.historyBuffers.get(key) || [] : [];
    if (key) {
      state.historyBuffers.delete(key);
      state.historyMode.delete(key);
      setHistoryLoading(key, false);
      state.historyHasMoreBefore.set(key, hasMoreBefore);
      if (state.loadingConversationKey === key) state.loadingConversationKey = null;
    }

    let mode = pendingMode;
    if (!mode) {
      if (isThemeRefresh) {
        mode = "replace";
      } else if (wasLoading) {
        mode = "replace";
      } else if (
        state.chatView &&
        typeof state.chatView.messageNodeCount === "function" &&
        state.chatView.messageNodeCount() > 0 &&
        mapped.length > 0
      ) {
        mode = "prepend";
      } else {
        mode = "replace";
      }
    }
    const merged = mode === "replace" ? mergeHistoryMessages(mapped, buffered) : mapped;

    if (key) {
      if (mode === "replace" && !isThemeRefresh) {
        const existingCount = state.messageCounts.get(key) || 0;
        state.messageCounts.set(key, Math.max(existingCount, merged.length));
      } else if (mapped.length > 0) {
        state.messageCounts.set(key, (state.messageCounts.get(key) || 0) + mapped.length);
      }
      const tail = merged.length > 0 ? merged[merged.length - 1] : null;
      const currentLast = state.lastMessageIds.get(key);
      if (tail && tail.id && messageIdIsNewer(tail.id, currentLast)) {
        state.lastMessageIds.set(key, tail.id);
      }
      scheduleEmptyStateUpdate();
    }
    if (!state.chatView) return;
    if (!isActiveConversation(serverId, channelId)) return;
    if (key) state.historyLoaded.add(key);
    syncComposerConversation(serverId, channelId);
    const view = state.chatView;
    if (mode === "replace") {
      if (typeof view.replaceMessages === "function") {
        view.replaceMessages(merged, { readMarker: readMarker });
      }
      if (typeof view.setHasMoreBefore === "function") {
        view.setHasMoreBefore(hasMoreBefore);
      }
      if (typeof view.setHistoryLoading === "function") {
        view.setHistoryLoading(false);
      }
      if (buffered.length > 0 && mapped.length === 0) {
        // Buffered messages were already merged into the replacement above.
      }
    } else {
      if (mapped.length > 0 && typeof view.prependHistory === "function") {
        view.prependHistory(mapped);
      }
      if (typeof view.setHasMoreBefore === "function") {
        view.setHasMoreBefore(hasMoreBefore);
      }
      if (typeof view.setHistoryLoading === "function") {
        view.setHistoryLoading(false);
      }
      if (buffered.length > 0) {
        for (const message of buffered) {
          if (typeof view.appendMessage === "function") view.appendMessage(message);
        }
      }
    }
    if (
      state.pendingJump &&
      key === conversationKey(state.pendingJump.serverId, state.pendingJump.channelId)
    ) {
      if (
        typeof view.highlightMessage === "function" &&
        view.highlightMessage(state.pendingJump.messageId, 1500)
      ) {
        state.pendingJump = null;
      }
    }
    if (isActiveConversation(serverId, channelId)) maybeMarkActiveChannelRead();
  }

  function handleTopicChanged(ev) {
    const serverId = asId(ev.server_id);
    const channelId = asId(ev.channel_id);
    if (!serverId || !channelId) return;
    const key = conversationKey(serverId, channelId);
    let spans = null;
    if (Array.isArray(ev.topic_spans)) {
      spans = [];
      for (const raw of ev.topic_spans) {
        const normalized = normalizeSpan(raw);
        if (normalized) spans.push(normalized);
      }
    }
    let topic = null;
    if (typeof ev.topic === "string") {
      topic = ev.topic;
    } else if (typeof ev.topic_text === "string") {
      topic = ev.topic_text;
    } else if (spans && spans.length > 0) {
      topic = spans
        .map(function (span) {
          return span && typeof span.text === "string" ? span.text : "";
        })
        .join("");
    }
    if (topic === null && spans === null) return;
    const existing = state.topicByConversation.get(key);
    const setBy =
      typeof ev.set_by === "string"
        ? ev.set_by
        : existing && typeof existing.setBy === "string"
          ? existing.setBy
          : null;
    state.topicByConversation.set(key, {
      text: typeof topic === "string" ? topic : "",
      spans: spans && spans.length > 0 ? spans : null,
      setBy: setBy,
    });
    const info = getActiveConversation();
    if (info && info.key === key) {
      renderChatHeader();
    }
  }

  function normalizeMember(raw) {
    if (!raw || typeof raw !== "object") return null;
    const nick =
      typeof raw.nick === "string"
        ? raw.nick
        : typeof raw.key === "string"
          ? raw.key
          : typeof raw.name === "string"
            ? raw.name
            : "";
    if (!nick) return null;
    const rank =
      typeof raw.highest_prefix === "string"
        ? raw.highest_prefix
        : typeof raw.prefix === "string"
          ? raw.prefix
          : typeof raw.rank === "string"
            ? raw.rank
            : "";
    return {
      nick: nick,
      rank: rank,
      away: raw.is_away === true || raw.away === true,
    };
  }

  function handleMembersDelta(ev) {
    const serverId = asId(ev.server_id);
    const channelId = asId(ev.channel_id);
    if (!serverId || !channelId) return;
    const key = conversationKey(serverId, channelId);
    let members = state.membersByConversation.get(key);
    if (!Array.isArray(members)) members = [];

    if (Array.isArray(ev.members)) {
      const replaced = [];
      for (const raw of ev.members) {
        const member = normalizeMember(raw);
        if (member) replaced.push(member);
      }
      members = replaced;
    } else {
      if (Array.isArray(ev.added)) {
        for (const raw of ev.added) {
          const member = normalizeMember(raw);
          if (!member) continue;
          const existing = members.find((m) => m.nick === member.nick);
          if (existing) {
            existing.rank = member.rank || existing.rank;
            existing.away = member.away;
          } else {
            members.push(member);
          }
        }
      }
      if (Array.isArray(ev.updated)) {
        for (const raw of ev.updated) {
          const member = normalizeMember(raw);
          if (!member) continue;
          const existing = members.find((m) => m.nick === member.nick);
          if (existing) {
            existing.rank = member.rank;
            existing.away = member.away;
          } else {
            members.push(member);
          }
        }
      }
      if (Array.isArray(ev.removed)) {
        for (const raw of ev.removed) {
          const nick =
            typeof raw === "string"
              ? raw
              : raw && typeof raw === "object"
                ? raw.nick || raw.key || ""
                : "";
          if (!nick) continue;
          members = members.filter((m) => m.nick !== nick);
        }
      }
    }

    state.membersByConversation.set(key, members);
    const server = findServer(serverId);
    const channel = server ? findChannel(server, channelId) : null;
    if (channel) {
      channel.memberCount = members.length;
    }
    if (isActiveConversation(serverId, channelId)) {
      refreshActiveMembers();
      renderChatHeader();
    }
  }

  function handleTypingUpdated(ev) {
    if (!state.chatView || typeof state.chatView.setTypingUsers !== "function") return;
    const serverId = asId(ev.server_id);
    const channelId = asId(ev.channel_id);
    if (serverId && channelId && !isActiveConversation(serverId, channelId)) return;
    const typers = Array.isArray(ev.active_typers)
      ? ev.active_typers.filter((nick) => typeof nick === "string")
      : [];
    state.chatView.setTypingUsers(typers);
  }

  function handleSearchResults(ev) {
    const incomingRequestId = asId(ev.request_id);
    if (state.lastSearchRequestId !== null) {
      if (
        !incomingRequestId ||
        incomingRequestId !== String(state.lastSearchRequestId)
      ) {
        return;
      }
    }
    const rawHits = Array.isArray(ev.hits)
      ? ev.hits
      : Array.isArray(ev.results)
        ? ev.results
        : null;
    if (!rawHits) return;
    const layout = layoutApi();
    if (!layout || typeof layout.setSearchResults !== "function") return;
    const layoutState = getLayoutState();
    if (layoutState && typeof layoutState.searchQuery === "string") {
      const currentQuery = layoutState.searchQuery.trim();
      if (currentQuery === "" || currentQuery !== state.lastSearchQuery) {
        if (currentQuery === "") layout.setSearchResults([]);
        return;
      }
    }
    const results = [];
    for (const hit of rawHits) {
      if (!hit || typeof hit !== "object") continue;
      const rawTimestamp =
        typeof hit.timestamp_ms === "number"
          ? hit.timestamp_ms
          : typeof hit.timestampMs === "number"
            ? hit.timestampMs
            : null;
      const time =
        rawTimestamp !== null
          ? formatTimeLabel(rawTimestamp)
          : typeof hit.time === "string"
            ? hit.time
            : "";
      const rawSnippetStart =
        typeof hit.snippet_match_start === "number"
          ? hit.snippet_match_start
          : typeof hit.snippetMatchStart === "number"
            ? hit.snippetMatchStart
            : null;
      const rawSnippetEnd =
        typeof hit.snippet_match_end === "number"
          ? hit.snippet_match_end
          : typeof hit.snippetMatchEnd === "number"
            ? hit.snippetMatchEnd
            : null;
      const channelName =
        typeof hit.channel_name === "string"
          ? hit.channel_name
          : typeof hit.channelName === "string"
            ? hit.channelName
            : "";
      results.push({
        id: asId(hit.msg_id) || asId(hit.id) || "",
        nick:
          typeof hit.nick === "string"
            ? hit.nick
            : typeof hit.sender === "string"
              ? hit.sender
              : "",
        time: time,
        text:
          typeof hit.snippet === "string"
            ? hit.snippet
            : typeof hit.text === "string"
              ? hit.text
              : "",
        snippetMatchStart: rawSnippetStart,
        snippetMatchEnd: rawSnippetEnd,
        serverId: asId(hit.server_id),
        channelId: asId(hit.channel_id),
        channelName: channelName,
      });
    }
    layout.setSearchResults(results);
  }

  function handleQuickSwitchResults(ev) {
    const items = ev && Array.isArray(ev.items) ? ev.items : [];
    const mapped = [];
    for (const item of items) {
      if (!item || typeof item !== "object") continue;
      const kindRaw = typeof item.kind === "string" ? item.kind.trim().toLowerCase() : "channel";
      const kind = kindRaw === "network" ? "network" : kindRaw === "dm" ? "dm" : "channel";
      const serverId = asId(item.server_id);
      const parsedChannelId = asId(item.channel_id);
      const channelId = parsedChannelId !== null ? parsedChannelId : kind === "network" ? "0" : null;
      if (kind === "network") {
        if (!serverId) continue;
      } else if (!channelId) {
        continue;
      }
      mapped.push({
        kind: kind,
        label:
          typeof item.label === "string" && item.label.length > 0
            ? item.label
            : String(channelId),
        serverName: typeof item.server_name === "string" ? item.server_name : "",
        serverId: serverId,
        channelId: channelId || "0",
        score: typeof item.score === "number" && Number.isFinite(item.score) ? item.score : null,
      });
    }
    state.quickSwitchItems = mapped;
    const controller = state.quickSwitchController;
    if (controller && typeof controller.setResults === "function") {
      let forQuery = state.quickSwitchQuery;
      if (Array.isArray(state.quickSwitchPending) && state.quickSwitchPending.length > 0) {
        forQuery = state.quickSwitchPending.shift();
      }
      controller.setResults(mapped, forQuery);
    }
  }

  function handleChannelListResults(ev) {
    const api = joinModalApi();
    if (api && typeof api.handleResults === "function") {
      api.handleResults(ev && typeof ev === "object" ? ev : {});
    }
  }

  function normalizeSeverity(value) {
    if (typeof value !== "string") return "info";
    return NOTICE_SEVERITIES[value.toLowerCase()] || "info";
  }

  function sanitizeNick(value) {
    if (typeof value !== "string") return "";
    const trimmed = value.trim();
    if (trimmed.length === 0 || trimmed.length > 32) return "";
    if (/[\s\u0000-\u001F\u007F]/.test(trimmed)) return "";
    return trimmed;
  }

  function openServerEditor(serverId) {
    const id = asId(serverId);
    if (
      window.zircNetworkModal &&
      typeof window.zircNetworkModal.openEdit === "function"
    ) {
      window.zircNetworkModal.openEdit(id);
      return;
    }
    const onboarding = onboardingApi();
    if (onboarding && typeof onboarding.openEdit === "function") {
      onboarding.openEdit(id);
      return;
    }
    emit("open_edit_server", { server_id: id });
  }

  function promptNickChange() {
    const input = document.getElementById("composer-input");
    if (!input) return;
    if (typeof input.focus === "function") input.focus();
    const current = typeof input.value === "string" ? input.value : "";
    if (current.trim().length === 0) {
      input.value = "/nick ";
      if (typeof input.setSelectionRange === "function") {
        try {
          input.setSelectionRange(input.value.length, input.value.length);
        } catch (_err) {
          // Selection is best-effort.
        }
      }
    } else if (typeof input.select === "function") {
      input.select();
    }
  }

  function handleNoticeAction(action, entry) {
    if (!action || typeof action !== "object" || typeof action.type !== "string") return;
    const serverId = asId(action.server_id) || (entry ? entry.serverId : null);
    if (action.type === "use_alternate_nick") {
      const nick = sanitizeNick(action.nick);
      if (nick) {
        const payload = { text: "/nick " + nick, reply_to: null };
        if (serverId) payload.server_id = serverId;
        emit("send_message", payload);
      }
      if (entry) dismissNotice(entry.id);
    } else if (action.type === "reconnect_now") {
      const target = asId(action.server_id) || serverId || activeIds().serverId;
      if (target) emit("connect_server", { server_id: target });
      if (entry && entry.kind === "notice") dismissNotice(entry.id);
    } else if (action.type === "edit_credentials") {
      openServerEditor(serverId);
      if (entry) dismissNotice(entry.id);
    } else if (action.type === "change_nick") {
      promptNickChange();
    }
  }

  function helpPopoverFocusables(root) {
    if (!root || typeof root.querySelectorAll !== "function") return [];
    return Array.prototype.slice.call(
      root.querySelectorAll(
        'button, a[href], input, select, textarea, [tabindex]:not([tabindex="-1"])'
      )
    );
  }

  function closeHelpPopover(restoreFocus) {
    if (typeof state.helpPopoverCloseHandler === "function") {
      document.removeEventListener("keydown", state.helpPopoverCloseHandler, true);
      state.helpPopoverCloseHandler = null;
    }
    const existing = document.getElementById("zirc-help-popover");
    if (existing && existing.parentNode) {
      existing.parentNode.removeChild(existing);
    }
    const target = state.helpPopoverReturnFocus;
    state.helpPopoverReturnFocus = null;
    if (
      restoreFocus !== false &&
      target &&
      typeof target.focus === "function" &&
      (typeof document.contains !== "function" || document.contains(target))
    ) {
      try {
        target.focus();
      } catch (_err) {
        // Focus restoration is best-effort.
      }
    }
  }

  function parseHelpLine(line) {
    const trimmed = String(line || "").trim();
    if (!trimmed) return null;
    let usage = trimmed;
    let description = "";
    const dash = trimmed.indexOf(" \u2014 ");
    if (dash >= 0) {
      usage = trimmed.slice(0, dash).trim();
      description = trimmed.slice(dash + 3).trim();
    }
    const match = usage.match(/^\/([A-Za-z0-9_-]+)/);
    const key = match ? match[1].toLowerCase() : "";
    if (key) {
      const candidate = t("commands.help." + key);
      if (candidate !== "commands.help." + key) {
        description = candidate;
      }
    }
    return { usage, description };
  }

  function renderHelpPopover(body) {
    state.helpPopoverBody = String(body || "");
    const host =
      document.getElementById("chat-area") ||
      document.getElementById("app") ||
      document.body;
    if (!host) return;
    const existingPop = document.getElementById("zirc-help-popover");
    const active = document.activeElement;
    let returnFocus = document.activeElement;
    if (existingPop && active && existingPop.contains(active)) {
      returnFocus = state.helpPopoverReturnFocus;
    } else if (existingPop) {
      returnFocus = state.helpPopoverReturnFocus || active;
    }
    closeHelpPopover(false);
    state.helpPopoverReturnFocus = returnFocus;
    const pop = document.createElement("section");
    pop.id = "zirc-help-popover";
    pop.className = "zirc-help-popover";
    pop.setAttribute("role", "dialog");
    pop.setAttribute("aria-modal", "false");
    pop.setAttribute("aria-label", t("help.aria"));
    pop.setAttribute("aria-labelledby", "zirc-help-popover-title");
    pop.setAttribute("tabindex", "-1");

    const header = document.createElement("header");
    header.className = "zirc-help-header";
    const title = document.createElement("h3");
    title.id = "zirc-help-popover-title";
    title.className = "zirc-help-title";
    title.textContent = t("help.title");
    header.appendChild(title);
    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "zirc-icon-btn";
    closeBtn.setAttribute("aria-label", t("help.close"));
    closeBtn.title = t("help.close");
    closeBtn.textContent = "\u00d7";
    closeBtn.addEventListener("click", function () {
      closeHelpPopover(true);
    });
    header.appendChild(closeBtn);
    pop.appendChild(header);

    const list = document.createElement("ul");
    list.className = "zirc-help-list";
    let count = 0;
    String(body || "")
      .split("\n")
      .forEach(function (line) {
        const parsed = parseHelpLine(line);
        if (!parsed || !parsed.usage) return;
        const item = document.createElement("li");
        item.className = "zirc-help-item";
        const command = document.createElement("span");
        command.className = "zirc-help-command";
        command.textContent = parsed.usage;
        item.appendChild(command);
        if (parsed.description) {
          const description = document.createElement("span");
          description.className = "zirc-help-description";
          description.textContent = parsed.description;
          item.appendChild(description);
        }
        list.appendChild(item);
        count += 1;
      });
    if (count === 0) {
      closeHelpPopover();
      return;
    }
    pop.appendChild(list);
    host.appendChild(pop);
    state.helpPopoverCloseHandler = function (event) {
      if (!event) return;
      if (event.key === "Escape" || event.key === "Esc") {
        event.preventDefault();
        event.stopPropagation();
        closeHelpPopover(true);
        return;
      }
      if (event.key !== "Tab") return;
      const focusables = helpPopoverFocusables(pop);
      if (focusables.length === 0) {
        event.preventDefault();
        pop.focus();
        return;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const current = document.activeElement;
      if (!pop.contains(current)) {
        event.preventDefault();
        first.focus();
        return;
      }
      if (event.shiftKey && current === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && current === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", state.helpPopoverCloseHandler, true);
    if (typeof closeBtn.focus === "function") closeBtn.focus();
    else if (typeof pop.focus === "function") pop.focus();
  }

  function deriveNoticeCode(ev) {
    if (typeof ev.notice_code === "string" && ev.notice_code.trim().length > 0) {
      return ev.notice_code.trim().toLowerCase();
    }
    if (typeof ev.code === "string" && ev.code.trim().length > 0) {
      return ev.code.trim().toLowerCase();
    }
    return "";
  }

  function noticeTranslation(code, suffix) {
    if (!code) return "";
    const key = "notice." + code + "." + suffix;
    const i18n = window.zircI18n;
    if (i18n && typeof i18n.has === "function" && i18n.has(key)) {
      return t(key);
    }
    return "";
  }

  function noticePriority(severity) {
    if (severity === "error") return 3;
    if (severity === "warn") return 2;
    return 1;
  }

  function updateSelfAwayBadge(away) {
    const next = Boolean(away);
    state.selfAway = next;
    const badge = document.getElementById("self-away-badge");
    if (badge) badge.hidden = !next;
    const dot = document.getElementById("self-status-dot");
    if (dot) dot.classList.toggle("is-away", next);
    const layout = layoutApi();
    if (layout && typeof layout.setSelfAway === "function") {
      layout.setSelfAway(next);
    }
  }

  function applyDnd(active) {
    const next = Boolean(active);
    state.dnd = next;
    const layout = layoutApi();
    if (layout && typeof layout.setDnd === "function") {
      layout.setDnd(next, { emit: false });
    }
  }

  document.addEventListener("zirc:dnd-changed", function (ev) {
    const active = Boolean(ev && ev.detail && ev.detail.active);
    state.dnd = active;
    emit("update_config", { notifications: { dnd: active } });
  });

  function clearEntryTimers(entry) {
    if (!entry) return;
    if (entry.timerId !== null && entry.timerId !== undefined) {
      window.clearTimeout(entry.timerId);
      entry.timerId = null;
    }
    if (entry.tickTimerId !== null && entry.tickTimerId !== undefined) {
      window.clearInterval(entry.tickTimerId);
      entry.tickTimerId = null;
    }
  }

  function dismissNotice(id) {
    const idx = state.notices.findIndex(function (entry) {
      return entry.id === id;
    });
    if (idx < 0) return;
    const entry = state.notices[idx];
    clearEntryTimers(entry);
    if (entry.card && entry.card.parentNode) {
      entry.card.parentNode.removeChild(entry.card);
    }
    state.notices.splice(idx, 1);
    if (state.notices.length <= MAX_VISIBLE_NOTICES) {
      state.noticesExpanded = false;
    }
    renderNoticeStack();
  }

  function dismissNoticesWhere(predicate) {
    const kept = [];
    for (const entry of state.notices) {
      if (predicate(entry)) {
        clearEntryTimers(entry);
        if (entry.card && entry.card.parentNode) {
          entry.card.parentNode.removeChild(entry.card);
        }
      } else {
        kept.push(entry);
      }
    }
    state.notices = kept;
    renderNoticeStack();
  }

  function dismissServerStateNotices(serverId, keepKey) {
    dismissNoticesWhere(function (entry) {
      if (entry.kind !== "state") return false;
      if (entry.serverId !== serverId) return false;
      return entry.key !== keepKey;
    });
  }

  function startCountdownTimer(entry) {
    const countdown = entry.notice && entry.notice.countdown;
    if (!countdown || typeof countdown !== "object") return;
    const remainingMs =
      entry.countdownRemainingMs !== undefined && entry.countdownRemainingMs !== null
        ? entry.countdownRemainingMs
        : Number(countdown.remainingMs);
    const safeMs = Number.isFinite(remainingMs) && remainingMs > 0 ? remainingMs : 0;
    entry.countdownEndMs = Date.now() + safeMs;
    const tick = function () {
      const parts = entry.card && entry.card.__zircNotice;
      const el = parts && parts.countdownEl;
      if (!el) return;
      const remaining = Math.max(
        0,
        Math.ceil((entry.countdownEndMs - Date.now()) / 1000)
      );
      if (remaining <= 0) {
        el.textContent = t("notice.reconnect_pending");
        if (entry.tickTimerId !== null && entry.tickTimerId !== undefined) {
          window.clearInterval(entry.tickTimerId);
          entry.tickTimerId = null;
        }
        return;
      }
      el.textContent = t("notice.reconnect_in", { seconds: remaining });
    };
    tick();
    if (safeMs > 0) {
      entry.tickTimerId = window.setInterval(tick, RECONNECT_TICK_MS);
    }
  }

  function startEntryTimers(entry) {
    clearEntryTimers(entry);
    if (entry.severity === "info" && !entry.persistent) {
      entry.timerId = window.setTimeout(function () {
        entry.timerId = null;
        dismissNotice(entry.id);
      }, NOTICE_INFO_TTL_MS);
    }
    startCountdownTimer(entry);
  }

  function ensureNoticeMoreButton() {
    if (state.noticeMoreButton) return state.noticeMoreButton;
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "zirc-notice-more";
    btn.addEventListener("click", function () {
      state.noticesExpanded = !state.noticesExpanded;
      renderNoticeStack();
    });
    state.noticeMoreButton = btn;
    return btn;
  }

  function sortedNotices() {
    return state.notices.slice().sort(function (a, b) {
      const diff = noticePriority(b.severity) - noticePriority(a.severity);
      if (diff !== 0) return diff;
      return a.id - b.id;
    });
  }

  function renderNoticeStack() {
    const host = document.getElementById("notice-stack");
    if (!host) return;
    const sorted = sortedNotices();
    const visibleCount = state.noticesExpanded
      ? sorted.length
      : Math.min(MAX_VISIBLE_NOTICES, sorted.length);
    const desired = [];
    for (let i = 0; i < visibleCount; i += 1) {
      desired.push(sorted[i].card);
    }
    if (sorted.length > MAX_VISIBLE_NOTICES) {
      const moreBtn = ensureNoticeMoreButton();
      const hiddenCount = sorted.length - MAX_VISIBLE_NOTICES;
      moreBtn.textContent = state.noticesExpanded
        ? t("notice.show_less")
        : t("notice.show_more", { count: hiddenCount });
      moreBtn.setAttribute("aria-expanded", state.noticesExpanded ? "true" : "false");
      desired.push(moreBtn);
    }
    const current = Array.from(host.children || []);
    for (const child of current) {
      if (desired.indexOf(child) < 0) host.removeChild(child);
    }
    for (let i = 0; i < desired.length; i += 1) {
      const node = desired[i];
      const existingChild = host.children ? host.children[i] || null : null;
      if (existingChild === node) continue;
      if (typeof host.insertBefore === "function") {
        host.insertBefore(node, existingChild);
      } else if (host.appendChild) {
        host.appendChild(node);
      }
    }
  }

  function refreshNoticeEntry(entry) {
    if (!entry || !entry.card || typeof entry.render !== "function") return;
    const onboarding = onboardingApi();
    if (!onboarding || typeof onboarding.updateNoticeCard !== "function") return;
    const next = entry.render();
    if (!next) return;
    entry.notice = next;
    entry.severity = next.severity || entry.severity;
    onboarding.updateNoticeCard(
      entry.card,
      next,
      function (action) {
        handleNoticeAction(action, entry);
      },
      function () {
        dismissNotice(entry.id);
      }
    );
  }

  function addNoticeEntry(spec) {
    const onboarding = onboardingApi();
    const host = document.getElementById("notice-stack");
    if (!onboarding || typeof onboarding.renderNoticeCard !== "function" || !host) {
      return null;
    }
    const build = function () {
      return typeof spec.render === "function" ? spec.render() : spec.notice;
    };
    const existing = state.notices.find(function (entry) {
      return entry.key === spec.key;
    });
    if (existing) {
      if (typeof spec.render === "function") existing.render = spec.render;
      existing.severity = spec.severity;
      existing.code = spec.code || "";
      existing.persistent = spec.persistent === true;
      existing.kind = spec.kind || existing.kind;
      existing.serverId = spec.serverId || existing.serverId;
      existing.countdownRemainingMs =
        spec.countdownRemainingMs !== undefined ? spec.countdownRemainingMs : null;
      existing.notice = build();
      if (
        typeof onboarding.updateNoticeCard === "function" &&
        existing.card
      ) {
        onboarding.updateNoticeCard(
          existing.card,
          existing.notice,
          function (action) {
            handleNoticeAction(action, existing);
          },
          function () {
            dismissNotice(existing.id);
          }
        );
      }
      startEntryTimers(existing);
      renderNoticeStack();
      return existing;
    }
    const entry = {
      id: state.noticeSeq + 1,
      key: spec.key,
      kind: spec.kind || "notice",
      severity: spec.severity,
      serverId: spec.serverId || null,
      code: spec.code || "",
      persistent: spec.persistent === true,
      render: typeof spec.render === "function" ? spec.render : null,
      notice: null,
      card: null,
      timerId: null,
      tickTimerId: null,
      countdownEndMs: 0,
      countdownRemainingMs:
        spec.countdownRemainingMs !== undefined ? spec.countdownRemainingMs : null,
    };
    entry.notice = build();
    state.noticeSeq += 1;
    entry.card = onboarding.renderNoticeCard(
      entry.notice,
      function (action) {
        handleNoticeAction(action, entry);
      },
      function () {
        dismissNotice(entry.id);
      }
    );
    if (!entry.card) return null;
    state.notices.push(entry);
    startEntryTimers(entry);
    renderNoticeStack();
    return entry;
  }

  function buildNoticeForEvent(ev, code, severity, rawAction, serverId) {
    const fallbackTitle = typeof ev.title === "string" ? ev.title : "";
    const fallbackBody = typeof ev.body === "string" ? ev.body : "";
    const title =
      noticeTranslation(code, "title") || fallbackTitle || t("notice.default_title");
    const body = noticeTranslation(code, "body") || fallbackBody;
    const primary = rawAction ? Object.assign({}, rawAction) : null;
    if (primary) {
      if (primary.type === "use_alternate_nick") {
        const nick = sanitizeNick(primary.nick);
        if (nick) primary.nick = nick;
        else primary.type = "";
      } else if (primary.type === "reconnect_now" || primary.type === "edit_credentials") {
        primary.server_id = asId(primary.server_id) || serverId;
      }
    }
    const actions = [];
    if (primary && primary.type) actions.push(primary);
    if (code === "nick_in_use") {
      actions.push({ type: "change_nick" });
    }
    if (code === "sasl_failed" && (!primary || primary.type !== "edit_credentials")) {
      if (serverId) actions.push({ type: "edit_credentials", server_id: serverId });
    }
    if (code === "tls_failed" || code === "disconnected") {
      actions.push({ type: "details" });
    }
    if (actions.length === 0 && severity !== "info" && body.length > 0) {
      actions.push({ type: "details" });
    }
    const kind = code === "kicked" ? "kick" : "notice";
    return {
      severity: severity,
      kind: kind,
      title: title,
      body: body,
      details: fallbackBody || body,
      actions: actions,
    };
  }

  function handleUserFriendlyNotice(ev) {
    const severity = normalizeSeverity(ev.severity);
    if (severity === "info" && typeof ev.title === "string" && ev.title === "Help") {
      renderHelpPopover(typeof ev.body === "string" ? ev.body : "");
      return;
    }
    const serverId = asId(ev.server_id);
    const rawAction =
      ev.action && typeof ev.action === "object" && typeof ev.action.type === "string"
        ? ev.action
        : null;
    const code = deriveNoticeCode(ev);
    if (code === "config_save_failed" || code === "config_invalid") {
      const settings = settingsApi();
      if (settings && typeof settings.revert === "function") {
        try {
          settings.revert();
        } catch (_err) {
          // Reverting optimistic settings is best-effort.
        }
      }
    }
    const joinApi = joinModalApi();
    if (joinApi && typeof joinApi.isListPending === "function" && joinApi.isListPending()) {
      const listCodes = [
        "channel_list_unavailable",
        "not_connected",
        "list_throttled",
        "invalid_list_filter",
        "unknown_server",
      ];
      if (
        code &&
        listCodes.indexOf(code) >= 0 &&
        typeof joinApi.handleListUnavailable === "function"
      ) {
        joinApi.handleListUnavailable(
          typeof ev.body === "string" ? ev.body : "",
          code
        );
      }
    }

    if (code === "away_on") {
      updateSelfAwayBadge(true);
      dismissNoticesWhere(function (entry) {
        return entry.kind === "away" && entry.serverId === serverId;
      });
      const renderAway = function () {
        const fallbackTitle = typeof ev.title === "string" ? ev.title : "";
        const fallbackBody = typeof ev.body === "string" ? ev.body : "";
        return {
          severity: "info",
          title: noticeTranslation(code, "title") || fallbackTitle || t("notice.default_title"),
          body: noticeTranslation(code, "body") || fallbackBody,
          actions: [],
        };
      };
      addNoticeEntry({
        key: "away|" + (serverId || "") + "|on",
        kind: "away",
        severity: "info",
        serverId: serverId,
        code: code,
        persistent: true,
        notice: renderAway(),
        render: renderAway,
      });
      return;
    }
    if (code === "away_off") {
      updateSelfAwayBadge(false);
      dismissNoticesWhere(function (entry) {
        return entry.kind === "away" && entry.serverId === serverId;
      });
    }

    const renderNotice = function () {
      return buildNoticeForEvent(ev, code, severity, rawAction, serverId);
    };
    const notice = renderNotice();
    if (state.onboardingMounted) {
      const saveFailureCodes = ["config_save_failed", "config_invalid"];
      const connectionFailureCodes = [
        "connection_failed",
        "tls_failed",
        "sasl_failed",
        "disconnected",
      ];
      if (saveFailureCodes.indexOf(code) >= 0) {
        setOnboardingConnectionError(notice.body || notice.title, notice.title);
      } else if (
        state.onboardingPendingServerId &&
        serverId === state.onboardingPendingServerId &&
        connectionFailureCodes.indexOf(code) >= 0
      ) {
        setOnboardingConnectionError(notice.body || notice.title, notice.title);
      }
    }
    const kind = notice.kind;
    const keyParts = [
      kind,
      serverId || "",
      code || (typeof ev.title === "string" ? ev.title : ""),
      rawAction && rawAction.type ? rawAction.type : "",
    ];
    addNoticeEntry({
      key: keyParts.join("|"),
      kind: kind,
      severity: severity,
      serverId: serverId,
      code: code,
      persistent: kind === "kick",
      notice: notice,
      render: renderNotice,
    });
  }

  function describeDisconnectReason(reason) {
    if (!reason || typeof reason !== "object") return "";
    const type = typeof reason.type === "string" ? reason.type : "";
    const message =
      typeof reason.message === "string" && reason.message.length > 0
        ? reason.message
        : "";
    if (type === "network_error") {
      return message ? t("disconnect.network_error_with", { message: message }) : t("disconnect.network_error");
    }
    if (type === "tls_error") {
      return message ? t("disconnect.tls_error_with", { message: message }) : t("disconnect.tls_error");
    }
    if (type === "sasl_failed") return t("disconnect.sasl_failed");
    if (type === "ping_timeout") return t("disconnect.ping_timeout");
    if (type === "server_closed") {
      return message ? t("disconnect.server_closed_with", { message: message }) : t("disconnect.server_closed");
    }
    if (type === "user_requested") return t("disconnect.user_requested");
    return "";
  }

  function syncServerStateNotice(serverId, stateName, stateObj, server) {
    const keyBase = "state|" + serverId;
    const networkName = function () {
      return server && server.name ? server.name : t("common.network_name", { id: serverId });
    };
    if (stateName === "registered") {
      dismissServerStateNotices(serverId, null);
      dismissNoticesWhere(function (entry) {
        return entry.kind === "away" && entry.serverId === serverId;
      });
      updateSelfAwayBadge(false);
      return;
    }
    if (stateName === "reconnecting") {
      const attemptRaw = Number(stateObj && stateObj.attempt);
      const attempt = Number.isFinite(attemptRaw) && attemptRaw > 0 ? Math.floor(attemptRaw) : 1;
      const retryRaw = Number(stateObj && stateObj.next_retry_ms);
      const remainingMs = Number.isFinite(retryRaw) && retryRaw > 0 ? retryRaw : 0;
      const keepKey = keyBase + "|reconnecting";
      dismissServerStateNotices(serverId, keepKey);
      dismissNoticesWhere(function (entry) {
        return entry.kind === "away" && entry.serverId === serverId;
      });
      updateSelfAwayBadge(false);
      const renderReconnecting = function () {
        const reasonText = describeDisconnectReason(stateObj && stateObj.last_error);
        return {
          severity: "warn",
          title: t("state.reconnecting.title"),
          body:
            t("state.reconnecting.body", { network: networkName(), attempt: attempt }) +
            (reasonText ? " " + reasonText : ""),
          actions: [{ type: "reconnect_now", server_id: serverId }],
          countdown: {
            attempt: attempt,
            remainingMs: remainingMs,
            seconds: Math.ceil(remainingMs / 1000),
          },
        };
      };
      addNoticeEntry({
        key: keepKey,
        kind: "state",
        severity: "warn",
        serverId: serverId,
        code: "reconnecting",
        persistent: true,
        countdownRemainingMs: remainingMs,
        notice: renderReconnecting(),
        render: renderReconnecting,
      });
      return;
    }
    if (stateName === "connecting" || stateName === "negotiating") {
      const hadReconnect = state.notices.some(function (entry) {
        return entry.key === keyBase + "|reconnecting";
      });
      if (!hadReconnect) return;
      const keepKey = keyBase + "|connecting";
      dismissServerStateNotices(serverId, keepKey);
      const renderConnecting = function () {
        return {
          severity: "info",
          title: t("state.connecting.title"),
          body: t("state.connecting.body", { network: networkName() }),
          actions: [],
        };
      };
      addNoticeEntry({
        key: keepKey,
        kind: "state",
        severity: "info",
        serverId: serverId,
        code: "reconnecting",
        persistent: true,
        notice: renderConnecting(),
        render: renderConnecting,
      });
      return;
    }
    if (stateName === "disconnected") {
      dismissServerStateNotices(serverId, null);
      dismissNoticesWhere(function (entry) {
        return entry.kind === "away" && entry.serverId === serverId;
      });
      updateSelfAwayBadge(false);
      const reason = stateObj && stateObj.reason;
      const reasonType = reason && typeof reason.type === "string" ? reason.type : "";
      if (!reason || reasonType === "user_requested") return;
      const renderDisconnected = function () {
        const detail = describeDisconnectReason(reason);
        return {
          severity: "error",
          title: t("state.disconnected.title"),
          body: t("state.disconnected.body", { network: networkName(), detail: detail }),
          details: detail,
          actions: [
            { type: "reconnect_now", server_id: serverId },
            { type: "details" },
          ],
        };
      };
      addNoticeEntry({
        key: keyBase + "|disconnected",
        kind: "state",
        severity: "error",
        serverId: serverId,
        code: "disconnected",
        persistent: true,
        notice: renderDisconnected(),
        render: renderDisconnected,
      });
    }
  }

  function handleMessageDeliveryUpdated(ev) {
    const serverId = asId(ev.server_id);
    const channelId = asId(ev.channel_id);
    const msgId = asId(ev.msg_id) || asId(ev.msgId) || asId(ev.id);
    const delivery = typeof ev.delivery === "string" ? ev.delivery.trim().toLowerCase() : "";
    if (!msgId || !delivery) return;
    if (serverId && channelId && !isActiveConversation(serverId, channelId)) {
      return;
    }
    const view = state.chatView;
    if (!view || typeof view.updateDelivery !== "function") return;
    const serverMsgid =
      typeof ev.server_msgid === "string"
        ? ev.server_msgid
        : typeof ev.serverMsgId === "string"
          ? ev.serverMsgId
          : "";
    try {
      view.updateDelivery(msgId, delivery, serverMsgid);
    } catch (err) {
      reportError("updateDelivery", err);
    }
  }

  function handleReactionUpdated(ev) {
    const targetId = asId(ev.target_msgid) || asId(ev.target_msg_id) || asId(ev.msg_id);
    const emoji = typeof ev.emoji === "string" ? ev.emoji : "";
    if (!targetId || !emoji) return;
    const count = toCount(ev.count);
    const list = document.getElementById("timeline-items");
    if (!list) return;
    const articles = list.querySelectorAll(".zirc-message");
    for (const article of articles) {
      const msgId = article.getAttribute("data-msg-id") || "";
      const serverMsgId = article.getAttribute("data-server-msgid") || "";
      if (msgId !== targetId && serverMsgId !== targetId) continue;

      let row = article.querySelector(".zirc-reactions");
      const buttons = row ? row.querySelectorAll(".zirc-reaction") : [];
      let matched = null;
      for (const btn of buttons) {
        const text = btn.textContent || "";
        if (text === emoji || text.startsWith(emoji + " ")) {
          matched = btn;
          break;
        }
      }

      if (count <= 0) {
        if (matched && matched.parentNode) {
          matched.parentNode.removeChild(matched);
        }
        if (row && row.querySelectorAll(".zirc-reaction").length === 0 && row.parentNode) {
          row.parentNode.removeChild(row);
        }
        continue;
      }

      if (matched) {
        matched.textContent = emoji + " " + String(count);
        if (typeof ev.reacted_by_me === "boolean") {
          matched.setAttribute("aria-pressed", ev.reacted_by_me ? "true" : "false");
        }
        continue;
      }

      if (!row) {
        const body = article.querySelector(".zirc-message-body");
        if (!body) continue;
        row = document.createElement("div");
        row.className = "zirc-reactions";
        row.setAttribute("role", "group");
        row.setAttribute("aria-label", t("chat.reactions"));
        body.appendChild(row);
      }

      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "zirc-reaction";
      btn.setAttribute("aria-pressed", ev.reacted_by_me === true ? "true" : "false");
      btn.appendChild(document.createTextNode(emoji + " " + String(count)));
      const emitMsgId = msgId || targetId;
      btn.addEventListener("click", function () {
        emit("ToggleReaction", { msgId: emitMsgId, emoji: emoji });
      });
      row.appendChild(btn);
    }
  }

  const THEME_VALUES = ["dark", "light", "slate", "high-contrast", "system"];
  const DEFAULT_THEME = "dark";

  function normalizeTheme(theme) {
    if (typeof theme !== "string") return null;
    const normalized = theme.trim().toLowerCase();
    return THEME_VALUES.indexOf(normalized) >= 0 ? normalized : null;
  }

  function reportUnknownTheme(theme) {
    const raw = typeof theme === "string" ? theme.slice(0, 64) : String(theme);
    handleUserFriendlyNotice({
      severity: "warning",
      title: t("notice.unknown_theme.title"),
      body: t("notice.unknown_theme.body_with", { value: raw }),
      action: null,
    });
  }

  function resolveSystemTheme() {
    let media = state.themeMedia;
    if (!media && typeof window.matchMedia === "function") {
      try {
        media = window.matchMedia("(prefers-color-scheme: dark)");
      } catch (_err) {
        media = null;
      }
    }
    if (media && typeof media.matches === "boolean") {
      return media.matches ? "dark" : "light";
    }
    return DEFAULT_THEME;
  }

  function refreshActiveWindowForTheme() {
    // Temporary recolor hook: request the visible history window anchored on the
    // last known message so the engine can recompute per-theme nick colors and
    // avatars. Full replacement lands with TASK-05.02.
    const active = activeIds();
    if (!active.serverId || !active.channelId) return false;
    const key = conversationKey(active.serverId, active.channelId);
    const lastId = state.lastMessageIds.get(key);
    if (lastId === undefined || lastId === null || lastId === "") return false;
    const anchorText = String(lastId);
    if (!/^[0-9]+$/.test(anchorText) || /^0+$/.test(anchorText)) return false;
    const numeric = Number(anchorText);
    const messageId =
      Number.isSafeInteger(numeric) && numeric > 0 ? numeric : anchorText;
    state.themeRefreshKey = key;
    state.historyMode.set(key, "replace");
    setHistoryLoading(key, true);
    state.historyBuffers.set(key, []);
    emit("jump_to_message", {
      server_id: active.serverId,
      channel_id: active.channelId,
      message_id: messageId,
    });
    return true;
  }

  function applyTheme(theme, options) {
    const normalized = normalizeTheme(theme);
    let resolved = normalized;
    if (!resolved) {
      reportUnknownTheme(theme);
      resolved = DEFAULT_THEME;
    }
    const nextResolved = resolved === "system" ? resolveSystemTheme() : resolved;
    const changed =
      state.theme !== resolved || state.resolvedTheme !== nextResolved;
    state.theme = resolved;
    state.resolvedTheme = nextResolved;
    document.documentElement.setAttribute("data-theme", resolved);
    if (changed && !(options && options.skipRefresh)) {
      refreshActiveWindowForTheme();
    }
    return resolved;
  }

  function setTheme(theme) {
    const normalized = normalizeTheme(theme);
    if (!normalized) {
      // Invalid values fall back to dark with a notice and are not persisted.
      applyTheme(theme);
      return state.theme;
    }
    emit("update_config", { appearance: { theme: normalized } });
    applyTheme(normalized);
    return state.theme;
  }

  function handleSystemThemeChange(event) {
    if (state.theme !== "system") return;
    const resolved =
      event && typeof event.matches === "boolean"
        ? event.matches
          ? "dark"
          : "light"
        : resolveSystemTheme();
    if (resolved === state.resolvedTheme) return;
    state.resolvedTheme = resolved;
    // Keep the explicit "system" marker; the CSS media queries resolve live.
    document.documentElement.setAttribute("data-theme", "system");
    refreshActiveWindowForTheme();
  }

  function installThemeMediaListener() {
    if (state.themeMedia) return;
    if (typeof window.matchMedia !== "function") return;
    try {
      const media = window.matchMedia("(prefers-color-scheme: dark)");
      state.themeMedia = media;
      if (media && typeof media.addEventListener === "function") {
        media.addEventListener("change", handleSystemThemeChange);
      } else if (media && typeof media.addListener === "function") {
        media.addListener(handleSystemThemeChange);
      }
    } catch (_err) {
      state.themeMedia = null;
    }
  }

  function stringListOf(value) {
    if (!Array.isArray(value)) return [];
    return value.filter(function (item) {
      return typeof item === "string";
    });
  }

  function applyServerProfile(raw) {
    if (!raw || typeof raw !== "object") return null;
    const serverId = asId(raw.server_id);
    if (!serverId) return null;
    const server = ensureServer(serverId);
    if (typeof raw.name === "string" && raw.name.length > 0) server.name = raw.name;
    if (typeof raw.profile_id === "string" && raw.profile_id.length > 0) {
      server.profileId = raw.profile_id;
    }
    if (typeof raw.host === "string") server.host = raw.host;
    if (typeof raw.port === "number") server.port = raw.port;
    if (typeof raw.tls === "boolean") {
      server.tls = raw.tls;
      server.tlsEnabled = raw.tls;
    }
    if (typeof raw.accent_color === "string") server.accentColor = raw.accent_color;
    else if (typeof raw.accentColor === "string") server.accentColor = raw.accentColor;
    if (typeof raw.accent_fg === "string") server.accentFg = raw.accent_fg;
    else if (typeof raw.accentFg === "string") server.accentFg = raw.accentFg;
    if (typeof raw.nick === "string") server.nick = raw.nick;
    server.altNicks = stringListOf(raw.alt_nicks || raw.altNicks);
    server.username =
      typeof raw.username === "string" ? raw.username : "";
    server.realname =
      typeof raw.realname === "string" ? raw.realname : "";
    server.saslUsername =
      typeof raw.sasl_username === "string"
        ? raw.sasl_username
        : typeof raw.saslUsername === "string"
          ? raw.saslUsername
          : "";
    server.saslMechanism =
      typeof raw.sasl_mechanism === "string"
        ? raw.sasl_mechanism
        : typeof raw.saslMechanism === "string"
          ? raw.saslMechanism
          : "";
    server.hasSaslPassword =
      raw.has_sasl_password !== undefined
        ? Boolean(raw.has_sasl_password)
        : Boolean(server.hasSaslPassword);
    server.hasServerPassword =
      raw.has_server_password !== undefined
        ? Boolean(raw.has_server_password)
        : Boolean(server.hasServerPassword);
    if (typeof raw.autoconnect === "boolean") server.autoconnect = raw.autoconnect;
    server.perform = stringListOf(raw.perform);
    if (typeof raw.reconnect === "boolean") server.reconnect = raw.reconnect;
    else if (server.reconnect === undefined) server.reconnect = true;
    server.proxyKind =
      typeof raw.proxy_kind === "string" && raw.proxy_kind.length > 0
        ? raw.proxy_kind
        : server.proxyKind || "socks5";
    if (typeof raw.proxy_host === "string") server.proxyHost = raw.proxy_host;
    if (typeof raw.proxy_port === "number") server.proxyPort = raw.proxy_port;
    if (typeof raw.encoding === "string" && raw.encoding.length > 0) {
      server.encoding = raw.encoding;
    }
    server.autoJoin = stringListOf(raw.auto_join);
    const byteLimit =
      typeof raw.byte_limit === "number"
        ? raw.byte_limit
        : typeof raw.byteLimit === "number"
          ? raw.byteLimit
          : null;
    server.byteLimit =
      byteLimit !== null && Number.isFinite(byteLimit) && byteLimit >= 1
        ? Math.floor(byteLimit)
        : null;
    if (!server.status) server.status = "disconnected";
    return server;
  }

  function handleServerProfileUpdated(ev) {
    const server = applyServerProfile(ev);
    if (!server) return;
    const matchesPending =
      Boolean(state.onboardingPendingProfileId) &&
      typeof server.profileId === "string" &&
      server.profileId === state.onboardingPendingProfileId;
    if (matchesPending) {
      state.onboardingPendingServerId = server.id;
    } else if (state.servers.length > 0 && !state.onboardingPendingProfileId) {
      state.onboardingDismissed = true;
      dismissOnboarding();
    }
    refreshLayoutServers();
    refreshComposerChannels();
    syncComposerByteLimit(server.id);
    const active = activeIds();
    syncComposerConversation(active.serverId, active.channelId);
    scheduleEmptyStateUpdate();
  }

  function serverProfileForModal(serverId) {
    const sid = asId(serverId);
    if (!sid) return null;
    const srv = findServer(sid);
    if (!srv) return null;
    return {
      server_id: srv.id,
      profile_id: srv.profileId || srv.id,
      name: srv.name || "",
      host: srv.host || "",
      port: typeof srv.port === "number" ? srv.port : 6697,
      tls: srv.tls !== false,
      nick: srv.nick || "",
      alt_nicks: Array.isArray(srv.altNicks) ? srv.altNicks.slice() : [],
      username: srv.username || "",
      realname: srv.realname || "",
      sasl_username: srv.saslUsername || "",
      sasl_mechanism: srv.saslMechanism || "",
      has_sasl_password: Boolean(srv.hasSaslPassword),
      has_server_password: Boolean(srv.hasServerPassword),
      autoconnect: Boolean(srv.autoconnect),
      perform: Array.isArray(srv.perform) ? srv.perform.slice() : [],
      reconnect: srv.reconnect !== false,
      proxy_kind: srv.proxyKind || "socks5",
      proxy_host: srv.proxyHost || "",
      proxy_port: typeof srv.proxyPort === "number" ? srv.proxyPort : 1080,
      encoding: srv.encoding || "utf-8",
      byte_limit: typeof srv.byteLimit === "number" ? srv.byteLimit : 400,
      auto_join: Array.isArray(srv.autoJoin) ? srv.autoJoin.slice() : [],
    };
  }

  function serverProfilesForModal() {
    const out = [];
    for (const srv of state.servers) {
      const profile = serverProfileForModal(srv.id);
      if (profile) out.push(profile);
    }
    return out;
  }

  function handleUiConfigSnapshot(ev) {
    state.snapshotReceived = true;
    applyTheme(ev.theme, { skipRefresh: true });
    if (typeof ev.language === "string" && ev.language.length > 0) {
      applyLanguage(ev.language);
    }
    if (typeof ev.density === "string") setDensity(ev.density);
    if (typeof ev.font_scale === "number" && Number.isFinite(ev.font_scale)) {
      applyScale(ev.font_scale);
    }
    if (typeof ev.system_events === "string") {
      setSystemEventsMode(ev.system_events);
    }
    const enterMode =
      typeof ev.enter_mode === "string"
        ? ev.enter_mode
        : typeof ev.enterMode === "string"
          ? ev.enterMode
          : ev.messages &&
              typeof ev.messages === "object" &&
              typeof ev.messages.enter_mode === "string"
            ? ev.messages.enter_mode
            : null;
    if (enterMode) {
      const composer = composerApi();
      if (composer && typeof composer.setEnterMode === "function") {
        composer.setEnterMode(enterMode);
      }
    }
    const longMessageMode =
      typeof ev.long_message_mode === "string"
        ? ev.long_message_mode
        : typeof ev.longMessageMode === "string"
          ? ev.longMessageMode
          : ev.messages &&
              typeof ev.messages === "object" &&
              typeof ev.messages.long_message_mode === "string"
            ? ev.messages.long_message_mode
            : null;
    if (longMessageMode) {
      const composer = composerApi();
      if (composer && typeof composer.setLongMessageMode === "function") {
        composer.setLongMessageMode(longMessageMode);
      }
    }
    const list = Array.isArray(ev.servers) ? ev.servers : [];
    const seen = [];
    for (const raw of list) {
      const server = applyServerProfile(raw);
      if (!server) continue;
      seen.push(server.id);
    }
    state.servers = state.servers.filter((srv) => seen.indexOf(srv.id) >= 0);
    if (state.activeServerId !== null && seen.indexOf(state.activeServerId) < 0) {
      state.activeServerId = null;
      state.activeChannelId = null;
    }
    if (list.length === 0) {
      maybeMountOnboarding();
    } else {
      state.onboardingDismissed = true;
      state.onboardingPendingProfileId = null;
      state.onboardingPendingServerId = null;
      dismissOnboarding();
    }
    refreshLayoutServers();
    refreshComposerChannels();
    const active = activeIds();
    syncComposerConversation(active.serverId, active.channelId);
    renderChatHeader();
    scheduleEmptyStateUpdate();
  }

  function handleSettingsSnapshot(ev) {
    if (!ev || typeof ev !== "object") return;
    const settings = ev.settings && typeof ev.settings === "object" ? ev.settings : ev;
    const general = settings.general && typeof settings.general === "object" ? settings.general : {};
    const appearance =
      settings.appearance && typeof settings.appearance === "object" ? settings.appearance : {};
    const messages =
      settings.messages && typeof settings.messages === "object" ? settings.messages : {};
    if (typeof appearance.theme === "string" && appearance.theme.length > 0) {
      applyTheme(appearance.theme, { skipRefresh: true });
    }
    if (typeof appearance.density === "string" && appearance.density.length > 0) {
      setDensity(appearance.density);
    }
    if (typeof appearance.font_scale === "number" && Number.isFinite(appearance.font_scale)) {
      applyScale(appearance.font_scale);
    }
    if (typeof general.language === "string" && general.language.length > 0) {
      applyLanguage(general.language);
    }
    if (typeof messages.system_events === "string") {
      setSystemEventsMode(messages.system_events);
    }
    const shortcutsSettings =
      settings.shortcuts && typeof settings.shortcuts === "object" ? settings.shortcuts : {};
    const overrideMap =
      shortcutsSettings.overrides && typeof shortcutsSettings.overrides === "object"
        ? shortcutsSettings.overrides
        : {};
    const shortcuts = shortcutsApi();
    if (shortcuts && typeof shortcuts.applyOverrides === "function") {
      try {
        shortcuts.applyOverrides(overrideMap);
      } catch (err) {
        reportError("shortcutsSnapshot", err);
      }
    }
    const composer = composerApi();
    if (composer) {
      if (typeof messages.enter_mode === "string" && typeof composer.setEnterMode === "function") {
        composer.setEnterMode(messages.enter_mode);
      }
      if (
        typeof messages.long_message_mode === "string" &&
        typeof composer.setLongMessageMode === "function"
      ) {
        composer.setLongMessageMode(messages.long_message_mode);
      }
    }
    if (Array.isArray(settings.servers)) {
      for (const entry of settings.servers) {
        if (!entry || typeof entry !== "object") continue;
        const profileId = typeof entry.profile_id === "string" ? entry.profile_id : "";
        if (!profileId) continue;
        for (const server of state.servers) {
          if (server && (server.profileId === profileId || server.id === profileId)) {
            if (typeof entry.byte_limit === "number" && Number.isFinite(entry.byte_limit)) {
              server.byteLimit = Math.floor(entry.byte_limit);
            }
          }
        }
      }
      const active = activeIds();
      syncComposerByteLimit(active.serverId);
    }
    const api = settingsApi();
    if (api && typeof api.setSnapshot === "function") {
      try {
        api.setSnapshot(settings);
      } catch (err) {
        reportError("settingsSnapshot", err);
      }
    }
    const rawLog = rawLogApi();
    if (rawLog && typeof rawLog.setEnabled === "function") {
      const advanced =
        settings.advanced && typeof settings.advanced === "object" ? settings.advanced : {};
      try {
        rawLog.setEnabled(advanced.raw_log === true);
      } catch (err) {
        reportError("rawLogSnapshot", err);
      }
    }
    syncSettingsSelfNicks();
  }

  function openSettings(section) {
    const api = settingsApi();
    if (!api || typeof api.open !== "function") return false;
    try {
      const opened = api.open(typeof section === "string" ? section : undefined);
      return opened !== false;
    } catch (err) {
      reportError("openSettings", err);
      return false;
    }
  }

  function routeEvent(type, payload) {
    if (typeof type !== "string" || type.length === 0) return;
    if (type !== "ui_state_snapshot") applyLayoutWidths(payload);
    switch (type) {
      case "server_state_changed":
        handleServerStateChanged(payload);
        break;
      case "server_network_status":
        handleServerNetworkStatus(payload);
        break;
      case "channel_list_updated":
        handleChannelListUpdated(payload);
        break;
      case "channel_list_results":
        handleChannelListResults(payload);
        break;
      case "channel_mute_changed":
        handleChannelMuteChanged(payload);
        break;
      case "messages_appended":
        handleMessagesAppended(payload);
        break;
      case "history_window_loaded":
        handleHistoryWindowLoaded(payload);
        break;
      case "topic_changed":
        handleTopicChanged(payload);
        break;
      case "members_delta":
        handleMembersDelta(payload);
        break;
      case "typing_updated":
        handleTypingUpdated(payload);
        break;
      case "search_results":
        handleSearchResults(payload);
        break;
      case "thread_loaded":
        handleThreadLoaded(payload);
        break;
      case "quick_switch_results":
        handleQuickSwitchResults(payload);
        break;
      case "user_friendly_notice":
        handleUserFriendlyNotice(payload);
        break;
      case "message_delivery_updated":
        handleMessageDeliveryUpdated(payload);
        break;
      case "reaction_updated":
        handleReactionUpdated(payload);
        break;
      case "server_profile_updated":
        handleServerProfileUpdated(payload);
        break;
      case "ui_config_snapshot":
        handleUiConfigSnapshot(payload);
        break;
      case "ui_state_snapshot":
        handleUiStateSnapshot(payload);
        break;
      case "custom_emoji_packs_snapshot":
        if (window.zircEmoji && typeof window.zircEmoji.setCustomPacks === "function") {
          window.zircEmoji.setCustomPacks(payload.packs);
        }
        break;
      case "settings_snapshot":
        handleSettingsSnapshot(payload);
        break;
      case "raw_log_lines":
        handleRawLogLines(payload);
        break;
      case "config_updated":
        // The desktop shell appends a fresh settings_snapshot to the same batch.
        break;
      default:
        // Unknown event types are ignored for forward compatibility.
        break;
    }
  }

  function handleBridgeIn(event) {
    const detail = event && "detail" in event ? event.detail : null;
    let events = null;
    if (Array.isArray(detail)) {
      events = detail;
    } else if (detail && typeof detail === "object" && Array.isArray(detail.events)) {
      events = detail.events;
    } else if (detail && typeof detail === "object" && typeof detail.type === "string") {
      events = [detail];
    }
    if (!events) return;

    for (const rawEvent of events) {
      if (!rawEvent || typeof rawEvent !== "object") continue;
      const type = typeof rawEvent.type === "string" ? rawEvent.type : "";
      let merged = rawEvent;
      if (rawEvent.payload && typeof rawEvent.payload === "object") {
        merged = Object.assign({}, rawEvent.payload, rawEvent);
      }
      try {
        routeEvent(type, merged);
      } catch (err) {
        reportError("event " + type, err);
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Outgoing state synchronization
  // ---------------------------------------------------------------------------

  function enrichOutgoingPayload(payload) {
    if (!payload || typeof payload !== "object") return payload;
    const type = typeof payload.type === "string" ? payload.type : "";
    const inner = payload.payload && typeof payload.payload === "object" ? payload.payload : {};
    const active = activeIds();
    const extra = {};
    if (type === "send_message" || type === "typing") {
      if (!asId(inner.server_id) && active.serverId) extra.server_id = active.serverId;
      if (!asId(inner.channel_id) && active.channelId) extra.channel_id = active.channelId;
    } else if (type === "open_thread") {
      if (!asId(inner.server_id) && active.serverId) extra.server_id = active.serverId;
      if (!asId(inner.channel_id) && active.channelId) extra.channel_id = active.channelId;
      if (inner.request_id === undefined || inner.request_id === null) {
        state.threadRequestSeq += 1;
        extra.request_id = state.threadRequestSeq;
      }
      const requestId =
        extra.request_id !== undefined ? extra.request_id : inner.request_id;
      if (requestId !== undefined && requestId !== null) {
        state.openThreadRequestId = String(requestId);
      }
    } else if (type === "channel_search") {
      if (!asId(inner.server_id) && active.serverId) extra.server_id = active.serverId;
      if (!asId(inner.channel_id) && active.channelId) extra.channel_id = active.channelId;
      if (inner.request_id === undefined || inner.request_id === null) {
        state.searchRequestSeq += 1;
        state.lastSearchRequestId = String(state.searchRequestSeq);
        extra.request_id = state.searchRequestSeq;
      } else {
        state.lastSearchRequestId = String(inner.request_id);
      }
      if (typeof inner.scope !== "string" || inner.scope.length === 0) {
        extra.scope = "channel";
      }
      state.lastSearchQuery =
        typeof inner.query === "string" ? inner.query.trim() : "";
    } else if (type === "request_raw_log") {
      if (inner.request_id === undefined || inner.request_id === null) {
        state.rawLogRequestSeq += 1;
        extra.request_id = state.rawLogRequestSeq;
      }
      const requestId =
        extra.request_id !== undefined ? extra.request_id : inner.request_id;
      if (requestId !== undefined && requestId !== null) {
        state.rawLogRequestId = String(requestId);
      }
    } else if (type === "jump_to_message" || type === "request_history_window") {
      if (!asId(inner.server_id) && active.serverId) extra.server_id = active.serverId;
      if (!asId(inner.channel_id) && active.channelId) extra.channel_id = active.channelId;
      const limitNum =
        typeof inner.limit === "number" ? inner.limit : Number(inner.limit);
      if (Number.isFinite(limitNum)) {
        extra.limit = Math.max(1, Math.min(MAX_HISTORY_LIMIT, Math.floor(limitNum)));
      }
    } else if (
      type === "open_dm" ||
      type === "join_channel" ||
      type === "list_channels" ||
      type === "select_channel" ||
      type === "part_channel" ||
      type === "open_join_dialog"
    ) {
      if (!asId(inner.server_id) && active.serverId) extra.server_id = active.serverId;
    } else if (type === "connect_server" || type === "disconnect_server") {
      if (!asId(inner.server_id) && active.serverId) extra.server_id = active.serverId;
    } else if (type === "export_channel") {
      if (!asId(inner.server_id) && active.serverId) extra.server_id = active.serverId;
      if (!asId(inner.channel_id) && active.channelId) extra.channel_id = active.channelId;
    } else if (
      type === "toggle_favorite" ||
      type === "toggle_mute" ||
      type === "mark_read"
    ) {
      if (!asId(inner.server_id) && active.serverId) extra.server_id = active.serverId;
      if (!asId(inner.channel_id) && active.channelId) extra.channel_id = active.channelId;
    }
    const keys = Object.keys(extra);
    if (keys.length === 0) return payload;
    const merged = Object.assign({}, inner, extra);
    return Object.assign({}, payload, { payload: merged });
  }

  function installBridgeEnrichment() {
    const original = window.zircBridgeSend;
    if (typeof original !== "function") return;
    if (original.__zircEnriched === true) return;
    const wrapped = function (payload) {
      if (payload && typeof payload === "object" && payload.type === "send_message") {
        const inner =
          payload.payload && typeof payload.payload === "object" ? payload.payload : {};
        const text = typeof inner.text === "string" ? inner.text.trim() : "";
        const api = joinModalApi();
        if (
          api &&
          typeof api.openBrowse === "function" &&
          /^\/list(?:\s|$)/i.test(text)
        ) {
          // `/list` opens the UI channel browser instead of executing `/list`
          // in the engine (which would send a second, throttled LIST).
          return undefined;
        }
      }
      return original.call(window, enrichOutgoingPayload(payload));
    };
    wrapped.__zircEnriched = true;
    window.zircBridgeSend = wrapped;
  }

  function handleBridgeOut(event) {
    const detail = event && event.detail;
    if (!detail || typeof detail !== "object") return;
    const payload = detail.payload && typeof detail.payload === "object" ? detail.payload : {};
    try {
      if (detail.type === "send_message") {
        const text = typeof payload.text === "string" ? payload.text.trim() : "";
        const listMatch = /^\/list(?:\s+([\s\S]*))?$/i.exec(text);
        if (listMatch) {
          const api = joinModalApi();
          if (api && typeof api.openBrowse === "function") {
            api.openBrowse({
              serverId: state.activeServerId,
              filter: listMatch[1] ? listMatch[1].trim() : "",
            });
            return;
          }
        }
      }
      if (detail.type === "select_server") {
        const serverId = asId(payload.server_id);
        const serverChanged = Boolean(serverId && serverId !== state.activeServerId);
        if (serverId) {
          state.activeServerId = serverId;
          state.pendingLastChannel = null;
        }
        clearThreadView();
        const server = state.activeServerId ? findServer(state.activeServerId) : null;
        const currentChannelBelongs = Boolean(
          server && state.activeChannelId && findChannel(server, state.activeChannelId)
        );
        if (serverChanged || !currentChannelBelongs) {
          const nextChannel =
            server && Array.isArray(server.channels) && server.channels.length > 0
              ? server.channels[0]
              : null;
          const nextChannelId = nextChannel ? asId(nextChannel.id) : null;
          state.activeChannelId = nextChannelId;
          state.themeRefreshKey = null;
          state.pendingJump = null;
          const layout = layoutApi();
          if (layout && typeof layout.setServers === "function") {
            layout.setServers(state.servers, state.activeServerId, state.activeChannelId);
          }
          if (state.chatView && typeof state.chatView.replaceMessages === "function") {
            state.chatView.replaceMessages([]);
          }
          syncComposerConversation(state.activeServerId, nextChannelId);
          refreshActiveMembers();
          if (nextChannelId) {
            if (windowIsActive()) clearChannelUnread(state.activeServerId, nextChannelId);
            maybeMarkActiveChannelRead();
            requestHistoryForConversation(state.activeServerId, nextChannelId, "replace");
          }
        } else {
          const active = activeIds();
          syncComposerConversation(active.serverId, active.channelId);
        }
        renderChatHeader();
        scheduleEmptyStateUpdate();
        scheduleUiStateSync();
      } else if (detail.type === "select_channel") {
        const serverId = asId(payload.server_id);
        const channelId = asId(payload.channel_id);
        if (serverId) state.activeServerId = serverId;
        if (channelId) {
          state.activeChannelId = channelId;
          state.pendingLastChannel = null;
          state.themeRefreshKey = null;
          state.pendingJump = null;
          clearThreadView();
          syncComposerConversation(state.activeServerId, channelId);
          if (windowIsActive()) clearChannelUnread(state.activeServerId, channelId);
          refreshActiveMembers();
          maybeMarkActiveChannelRead();
          requestHistoryForConversation(state.activeServerId, channelId, "replace");
          renderChatHeader();
          scheduleEmptyStateUpdate();
          scheduleUiStateSync();
        }
      } else if (detail.type === "layout_changed") {
        syncHeaderToggleStates();
        scheduleUiStateSync();
      } else if (detail.type === "open_thread") {
        if (payload.request_id !== undefined && payload.request_id !== null) {
          state.openThreadRequestId = String(payload.request_id);
        } else {
          state.threadRequestSeq += 1;
          payload.request_id = state.threadRequestSeq;
          state.openThreadRequestId = String(payload.request_id);
        }
      } else if (detail.type === "close_thread") {
        state.openThreadRequestId = null;
        state.threadView = null;
      } else if (detail.type === "join_channel") {
        const name = typeof payload.name === "string" ? payload.name.trim() : "";
        if (name) {
          announce(t("announce.joining", { name: name }));
        }
      } else if (detail.type === "open_dm") {
        const nick =
          typeof payload.nick === "string"
            ? payload.nick.replace(/^@+/, "").trim()
            : "";
        if (nick) {
          announce(t("announce.opening_dm", { nick: nick }));
        }
      } else if (detail.type === "channel_search") {
        if (payload.request_id === undefined || payload.request_id === null) {
          state.searchRequestSeq += 1;
          payload.request_id = state.searchRequestSeq;
        }
        state.lastSearchRequestId = String(payload.request_id);
        state.lastSearchQuery =
          typeof payload.query === "string" ? payload.query.trim() : "";
      } else if (
        detail.type === "jump_to_message" ||
        detail.type === "request_history_window"
      ) {
        const payloadServerId = asId(payload.server_id);
        const payloadChannelId = asId(payload.channel_id);
        const anchorValue =
          payload.message_id !== undefined && payload.message_id !== null
            ? payload.message_id
            : payload.anchor;
        const anchorId = asId(anchorValue);
        if (payloadServerId && payloadChannelId && anchorId) {
          // Search-result jump: switch to the hit's conversation and request
          // an anchored history window; highlight once it is rendered.
          const sameConversation = isActiveConversation(payloadServerId, payloadChannelId);
          if (!sameConversation) {
            state.activeServerId = payloadServerId;
            state.activeChannelId = payloadChannelId;
            state.themeRefreshKey = null;
            state.loadingConversationKey = conversationKey(payloadServerId, payloadChannelId);
            const layout = layoutApi();
            if (layout && typeof layout.setServers === "function") {
              layout.setServers(state.servers, state.activeServerId, state.activeChannelId);
            }
            syncComposerConversation(payloadServerId, payloadChannelId);
            if (windowIsActive()) clearChannelUnread(payloadServerId, payloadChannelId);
            refreshActiveMembers();
            renderChatHeader();
            scheduleEmptyStateUpdate();
            try {
              if (typeof window.zircBridgeSend === "function") {
                window.zircBridgeSend({
                  type: "select_server",
                  payload: { server_id: payloadServerId },
                });
                window.zircBridgeSend({
                  type: "select_channel",
                  payload: { server_id: payloadServerId, channel_id: payloadChannelId },
                });
              }
            } catch (_err) {
              // Selection notifications are best-effort; the anchored request below carries ids.
            }
          }
          const key = conversationKey(payloadServerId, payloadChannelId);
          state.pendingJump = {
            serverId: payloadServerId,
            channelId: payloadChannelId,
            messageId: anchorId,
          };
          state.historyMode.set(key, "replace");
          setHistoryLoading(key, true);
          state.historyBuffers.set(key, []);
          if (
            sameConversation &&
            state.chatView &&
            typeof state.chatView.highlightMessage === "function"
          ) {
            try {
              state.chatView.highlightMessage(anchorId, 1500);
            } catch (_err) {
              // History reload will retry the highlight.
            }
          }
        } else {
          // Anchored scroll requests originate in chat.js without explicit
          // server/channel ids; app-level requests carry them and are ignored here.
          const hasTarget = Boolean(payloadServerId && payloadChannelId);
          if (!hasTarget) {
            const active = activeIds();
            if (active.serverId && active.channelId) {
              const key = conversationKey(active.serverId, active.channelId);
              const hasAnchor =
                payload.anchor !== undefined && payload.anchor !== null && payload.anchor !== "";
              const mode = hasAnchor ? "prepend" : "replace";
              state.historyMode.set(key, mode);
              setHistoryLoading(key, true);
              if (mode === "replace") state.historyBuffers.set(key, []);
            }
          }
        }
      } else if (detail.type === "open_join_dialog") {
        const sid =
          asId(payload.server_id) || asId(payload.serverId) || activeIds().serverId;
        const api = joinModalApi();
        if (api && typeof api.openJoinDialog === "function") {
          api.openJoinDialog({ serverId: sid, trigger: document.activeElement });
        }
      } else if (detail.type === "request_raw_log") {
        if (payload.request_id !== undefined && payload.request_id !== null) {
          state.rawLogRequestId = String(payload.request_id);
        }
      } else if (detail.type === "open_settings") {
        openSettings(typeof payload.section === "string" ? payload.section : undefined);
      } else if (detail.type === "open_add_server") {
        const api = networkModalApi();
        if (api && typeof api.openAdd === "function") api.openAdd({});
      } else if (detail.type === "open_edit_server") {
        const serverId = asId(payload.server_id);
        const api = networkModalApi();
        if (serverId && api && typeof api.openEdit === "function") {
          api.openEdit(serverId);
        }
      }
    } catch (err) {
      reportError("bridge-out", err);
    }
  }

  // ---------------------------------------------------------------------------
  // Shortcut actions
  // ---------------------------------------------------------------------------

  function selectConversation(serverId, channelId) {
    const sid = asId(serverId);
    const cid = asId(channelId);
    if (!cid) return;
    state.activeChannelId = cid;
    if (sid) state.activeServerId = sid;
    state.pendingLastChannel = null;
    state.pendingJump = null;

    const server = sid ? findServer(sid) : null;
    if (server) {
      const channel = findChannel(server, cid);
      if (channel && (channel.unread > 0 || channel.mentions > 0)) {
        channel.unread = 0;
        channel.mentions = 0;
        recomputeServerAggregates(server);
      }
    }

    const layout = layoutApi();
    if (layout && typeof layout.setServers === "function") {
      layout.setServers(state.servers, state.activeServerId, state.activeChannelId);
    }
    const key = conversationKey(state.activeServerId, cid);
    if (!(state.messageCounts.get(key) > 0)) {
      state.loadingConversationKey = key;
    }
    syncComposerConversation(state.activeServerId, cid);
    emit("select_server", { server_id: state.activeServerId });
    emit("select_channel", { server_id: state.activeServerId, channel_id: state.activeChannelId });
    refreshActiveMembers();
    renderChatHeader();
    if (state.chatView && typeof state.chatView.setTypingUsers === "function") {
      state.chatView.setTypingUsers([]);
    }
    scheduleEmptyStateUpdate();
    const label =
      (server && findChannel(server, cid) && findChannel(server, cid).name) || String(cid);
    announce(t("announce.opened", { name: label }));
  }

  function collectQuickSwitchFallbackItems() {
    const items = [];
    for (const server of state.servers) {
      if (!server || typeof server !== "object") continue;
      const serverId = asId(server.id);
      if (!serverId) continue;
      const name =
        typeof server.name === "string" && server.name.length > 0
          ? server.name
          : typeof server.host === "string" && server.host.length > 0
            ? server.host
            : serverId;
      const host = typeof server.host === "string" ? server.host : "";
      items.push({
        kind: "network",
        label: name,
        serverName: host && host !== name ? host : name,
        serverId: serverId,
        channelId: "0",
        score: null,
      });
      const channels = Array.isArray(server.channels) ? server.channels : [];
      for (const ch of channels) {
        if (!ch || typeof ch !== "object") continue;
        if (ch.kind === "status" || ch.status === true) continue;
        const channelId = asId(ch.id);
        if (!channelId) continue;
        items.push({
          kind: ch.kind === "dm" ? "dm" : "channel",
          label:
            typeof ch.name === "string" && ch.name.length > 0 ? ch.name : String(channelId),
          serverName: name,
          serverId: serverId,
          channelId: channelId,
          score: null,
        });
      }
    }
    return items;
  }

  function selectQuickSwitchItem(item) {
    if (!item || typeof item !== "object") return;
    const kind = typeof item.kind === "string" ? item.kind : "channel";
    if (kind === "settings") {
      if (typeof item.section === "string" && item.section.length > 0) {
        openSettings(item.section);
      }
      return;
    }
    if (kind === "network") {
      selectNetwork(item.serverId);
      return;
    }
    if (item.serverId !== null && item.serverId !== undefined && item.channelId) {
      selectConversation(item.serverId, item.channelId);
    }
  }

  function openQuickSwitcher() {
    const api = shortcutsApi();
    if (!api || typeof api.openQuickSwitcher !== "function") return;
    state.quickSwitchPending = [];
    state.quickSwitchQuery = "";
    const fallback = collectQuickSwitchFallbackItems();
    const initialItems =
      Array.isArray(state.quickSwitchItems) && state.quickSwitchItems.length > 0
        ? state.quickSwitchItems
        : fallback;
    function emitQuickQuery(query) {
      const next = typeof query === "string" ? query : "";
      state.quickSwitchQuery = next;
      state.quickSwitchPending.push(next);
      if (state.quickSwitchPending.length > 32) state.quickSwitchPending.shift();
      emit("quick_switch_query", { query: next, limit: 20 });
    }
    const controller = api.openQuickSwitcher({
      remoteItems: initialItems,
      onQueryChange: emitQuickQuery,
      onSelect: selectQuickSwitchItem,
    });
    state.quickSwitchController = controller && typeof controller === "object" ? controller : null;
    emitQuickQuery("");
  }

  function clickElement(id) {
    const node = document.getElementById(id);
    if (node && typeof node.click === "function") node.click();
  }

  function toggleSidebar() {
    const layoutState = getLayoutState();
    const collapsed = Boolean(layoutState && layoutState.sidebarCollapsed);
    clickElement(collapsed ? "btn-expand-sidebar" : "btn-collapse-sidebar");
  }

  function toggleUserList() {
    clickElement("btn-toggle-members");
  }

  function openSearch() {
    clickElement("btn-toggle-search");
  }

  // ---------------------------------------------------------------------------
  // Appearance: message density & UI scale (session-only until TASK-09.02)
  // ---------------------------------------------------------------------------

  function normalizeDensity(mode) {
    if (typeof mode !== "string") return null;
    const normalized = mode.trim().toLowerCase();
    return DENSITY_MODES.indexOf(normalized) >= 0 ? normalized : null;
  }

  function applyDensityClass(mode) {
    const app = document.getElementById("app");
    if (!app) return;
    for (let i = 0; i < DENSITY_CLASSES.length; i += 1) {
      app.classList.remove(DENSITY_CLASSES[i]);
    }
    app.classList.add("density-" + mode);
  }

  function setDensity(mode) {
    const normalized = normalizeDensity(mode);
    if (!normalized) return state.density;
    if (normalized === state.density) {
      applyDensityClass(normalized);
      return state.density;
    }

    const scroller = document.getElementById("timeline-viewport");
    const prevTop = scroller ? scroller.scrollTop : 0;
    const prevHeight = scroller ? scroller.scrollHeight : 0;
    const wasNearBottom = scroller
      ? scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <=
        SCROLL_BOTTOM_THRESHOLD_PX
      : true;

    state.density = normalized;
    applyDensityClass(normalized);

    if (scroller) {
      if (wasNearBottom) {
        scroller.scrollTop = scroller.scrollHeight;
      } else {
        const delta = scroller.scrollHeight - prevHeight;
        scroller.scrollTop = Math.max(0, prevTop + delta);
      }
    }
    return state.density;
  }

  function clampScale(scale) {
    const numeric = typeof scale === "number" ? scale : Number(scale);
    if (!Number.isFinite(numeric)) return state.scale;
    const clamped = Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, numeric));
    return Math.round(clamped * 100) / 100;
  }

  function applyScale(scale) {
    const next = clampScale(scale);
    state.scale = next;
    const rootStyle = document.documentElement && document.documentElement.style;
    if (rootStyle) {
      rootStyle.setProperty("--zirc-scale", String(next));
      // Legacy `zoom` from TASK-01.03 must not stack with the token scale.
      rootStyle.removeProperty("zoom");
    }
    return next;
  }

  function setZoom(delta) {
    const step = typeof delta === "number" && Number.isFinite(delta) ? delta : 0;
    const next = applyScale(state.scale + step);
    announce(t("announce.zoom", { percent: Math.round(next * 100) }));
    return next;
  }

  function resetZoom() {
    const next = applyScale(1);
    announce(t("announce.zoom_reset"));
    return next;
  }

  function channelsOfActiveServer() {
    const layoutState = getLayoutState();
    const servers = layoutState && Array.isArray(layoutState.servers) ? layoutState.servers : state.servers;
    const activeServerId =
      layoutState && layoutState.activeServerId !== undefined
        ? asId(layoutState.activeServerId)
        : state.activeServerId;
    let server = servers.find((srv) => srv && asId(srv.id) === activeServerId);
    if (!server && servers.length > 0) server = servers[0];
    if (!server || !Array.isArray(server.channels)) return { server: null, channels: [] };
    return { server: server, channels: server.channels };
  }

  function cycleChannel(delta, unreadOnly) {
    const info = channelsOfActiveServer();
    if (!info.server) return;
    let channels = info.channels;
    if (unreadOnly) {
      const unread = channels.filter((ch) => (ch.mentions || 0) > 0 || (ch.unread || 0) > 0);
      if (unread.length === 0) return;
      channels = unread;
    }
    if (channels.length === 0) return;
    const layoutState = getLayoutState();
    const currentChannelId = asId(
      layoutState && layoutState.activeChannelId !== undefined
        ? layoutState.activeChannelId
        : state.activeChannelId
    );
    let index = channels.findIndex((ch) => asId(ch.id) === currentChannelId);
    if (index < 0) index = delta > 0 ? -1 : 0;
    const next = channels[(index + delta + channels.length) % channels.length];
    if (next) selectConversation(info.server.id, next.id);
  }

  function selectNetwork(serverId) {
    const sid = asId(serverId);
    if (!sid) return false;
    const target = findServer(sid);
    if (!target) return false;
    state.activeServerId = sid;
    state.pendingLastChannel = null;
    refreshLayoutServers();
    emit("select_server", { server_id: sid });
    scheduleUiStateSync();
    announce(t("announce.network_selected", { name: target.name || target.id }));
    return true;
  }

  // Shortcut handler `selectChannelIndex` (Alt+1..9) activates the n-th network
  // in rail order (TASK-04.01); with no servers it is a no-op and >9 networks
  // are reached through the quick switcher.
  function selectNetworkByIndex(index) {
    const parsed = Number(index);
    if (!Number.isInteger(parsed) || parsed < 1) return false;
    const layout = layoutApi();
    if (layout && typeof layout.selectServerIndex === "function") {
      return layout.selectServerIndex(parsed) !== false;
    }
    const target = state.servers[parsed - 1];
    if (!target) return false;
    state.activeServerId = target.id;
    refreshLayoutServers();
    emit("select_server", { server_id: target.id });
    announce(t("announce.network_selected", { name: target.name || target.id }));
    return true;
  }

  function markAllRead() {
    const active = activeIds();
    let activeMarked = false;
    for (const server of state.servers) {
      for (const ch of server.channels || []) {
        const key = conversationKey(server.id, ch.id);
        const lastId = state.lastMessageIds.get(key);
        emit("mark_read", {
          server_id: server.id,
          channel_id: ch.id,
          up_to: lastId !== undefined && lastId !== null ? lastId : 0,
        });
        if (
          active.serverId &&
          active.channelId &&
          String(server.id) === String(active.serverId) &&
          String(ch.id) === String(active.channelId)
        ) {
          activeMarked = true;
        }
        ch.unread = 0;
        ch.mentions = 0;
      }
      server.unread = 0;
      server.mentions = 0;
    }
    if (!activeMarked && active.serverId && active.channelId) {
      const key = conversationKey(active.serverId, active.channelId);
      const lastId = state.lastMessageIds.get(key);
      emit("mark_read", {
        server_id: active.serverId,
        channel_id: active.channelId,
        up_to: lastId !== undefined && lastId !== null ? lastId : 0,
      });
      clearChannelUnread(active.serverId, active.channelId);
    }
    refreshLayoutServers();
    clearUnreadSeparatorForActive();
    const view = state.chatView;
    if (view && typeof view.jumpToBottom === "function") {
      try {
        view.jumpToBottom({ smooth: true, notify: false });
      } catch (err) {
        reportError("jumpToBottom", err);
      }
    }
    announce(t("announce.all_read"));
  }

  function connectServer(serverId) {
    const sid = asId(serverId) || activeIds().serverId;
    if (!sid) return;
    emit("connect_server", { server_id: sid });
  }

  function disconnectServer(serverId) {
    const sid = asId(serverId) || activeIds().serverId;
    if (!sid) return;
    emit("disconnect_server", { server_id: sid });
  }

  function exportChannel(serverId, channelId, format) {
    const active = activeIds();
    const sid = asId(serverId) || active.serverId;
    const cid = asId(channelId) || active.channelId;
    if (!sid || !cid) return false;
    let fmt = typeof format === "string" ? format.trim().toLowerCase() : "txt";
    if (fmt === "md") fmt = "markdown";
    if (["txt", "json", "markdown"].indexOf(fmt) < 0) fmt = "txt";
    emit("export_channel", { server_id: sid, channel_id: cid, format: fmt });
    return true;
  }

  function handleEscape() {
    const active = document.activeElement;
    if (active && active.id === "sidebar-filter-input" && active.value) {
      active.value = "";
      active.dispatchEvent(new Event("input", { bubbles: true }));
    } else if (active && active.id === "members-filter-input" && active.value) {
      active.value = "";
      active.dispatchEvent(new Event("input", { bubbles: true }));
    }
  }

  function isTextEntryTarget(target) {
    if (!target || typeof target !== "object") return false;
    const tag = typeof target.tagName === "string" ? target.tagName.toUpperCase() : "";
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT") return true;
    if (target.isContentEditable === true) return true;
    if (typeof target.closest === "function") {
      try {
        if (target.closest("#composer-container")) return true;
        if (target.closest('[contenteditable="true"]')) return true;
      } catch (_err) {
        // Non-DOM stubs have no closest(); fall through.
      }
    }
    return false;
  }

  function handleJumpBottomShortcut() {
    if (isTextEntryTarget(document.activeElement)) return false;
    jumpActiveConversationToBottom();
    return true;
  }

  function installShortcuts() {
    // Ctrl+K belongs exclusively to shortcuts.js (global registry). The
    // sidebar filter advertises it via .zirc-filter-hint and never steals it.
    const api = shortcutsApi();
    if (!api || typeof api.installShortcuts !== "function") return;
    api.installShortcuts({
      quickSwitch: openQuickSwitcher,
      search: openSearch,
      toggleSidebar: toggleSidebar,
      toggleUserList: toggleUserList,
      zoomIn: function () {
        setZoom(ZOOM_STEP);
      },
      zoomOut: function () {
        setZoom(-ZOOM_STEP);
      },
      zoomReset: resetZoom,
      prevChannel: function () {
        cycleChannel(-1, false);
      },
      nextChannel: function () {
        cycleChannel(1, false);
      },
      prevUnreadChannel: function () {
        cycleChannel(-1, true);
      },
      nextUnreadChannel: function () {
        cycleChannel(1, true);
      },
      selectChannelIndex: selectNetworkByIndex,
      markAllRead: markAllRead,
      openSettings: function () {
        openSettings();
      },
      openHelp: function () {
        if (typeof api.openShortcutsHelp === "function") api.openShortcutsHelp();
      },
      escape: handleEscape,
      jumpBottom: handleJumpBottomShortcut,
    });
  }

  function initChatView() {
    const chat = window.ZircChat;
    if (!chat || typeof chat.ZircChatView !== "function") return null;
    const scroller = document.getElementById("timeline-viewport");
    const list = document.getElementById("timeline-items");
    if (!scroller || !list) return null;
    return new chat.ZircChatView({
      scroller: scroller,
      list: list,
      typingBar: document.getElementById("typing-indicator"),
      jumpButton: document.getElementById("btn-jump-bottom"),
      liveRegion: document.getElementById("live-announcer"),
      systemEventsMode: state.systemEventsMode,
      onJumpToBottom: handleJumpToBottom,
    });
  }

  function syncComposerHeight() {
    const chatArea = document.getElementById("chat-area");
    const composer = document.getElementById("composer-container");
    if (!chatArea || !composer) return;
    if (!chatArea.style || typeof chatArea.style.setProperty !== "function") return;
    if (typeof chatArea.getBoundingClientRect !== "function") return;
    let height = 0;
    try {
      const chatRect = chatArea.getBoundingClientRect();
      const scroller = document.getElementById("timeline-viewport");
      if (scroller && typeof scroller.getBoundingClientRect === "function") {
        const scrollRect = scroller.getBoundingClientRect();
        if (chatRect && chatRect.bottom > scrollRect.bottom) {
          height = chatRect.bottom - scrollRect.bottom;
        }
      }
      if (!(height > 0) && typeof composer.getBoundingClientRect === "function") {
        const composerRect = composer.getBoundingClientRect();
        if (composerRect && composerRect.height > 0) {
          height = composerRect.height;
        }
      }
    } catch (_err) {
      return;
    }
    if (!(height > 0)) return;
    chatArea.style.setProperty(
      "--zirc-composer-height",
      String(Math.ceil(height)) + "px"
    );
  }

  function installComposerHeightSync() {
    syncComposerHeight();
    const composer = document.getElementById("composer-container");
    const typing = document.getElementById("typing-indicator");
    if (typeof window.ResizeObserver === "function") {
      try {
        const observer = new window.ResizeObserver(function () {
          syncComposerHeight();
        });
        if (composer) observer.observe(composer);
        if (typing) observer.observe(typing);
        state.composerResizeObserver = observer;
      } catch (_err) {
        // ResizeObserver is an enhancement; input/resize listeners still work.
      }
    }
    if (typeof window.addEventListener === "function") {
      window.addEventListener("resize", syncComposerHeight);
    }
    const input = document.getElementById("composer-input");
    if (input && typeof input.addEventListener === "function") {
      input.addEventListener("input", function () {
        syncComposerHeight();
      });
    }
  }

  function emitInitialLayout() {
    const layoutState = getLayoutState();
    const payload = {
      sidebar_collapsed: Boolean(layoutState && layoutState.sidebarCollapsed),
      context_collapsed: Boolean(layoutState && layoutState.contextCollapsed),
      collapsed_sections:
        layoutState && Array.isArray(layoutState.collapsedSections)
          ? layoutState.collapsedSections.slice()
          : [],
    };
    if (layoutState) {
      const sidebarWidth =
        layoutState.sidebar_width !== undefined
          ? layoutState.sidebar_width
          : layoutState.sidebarWidth;
      const contextWidth =
        layoutState.context_width !== undefined
          ? layoutState.context_width
          : layoutState.contextWidth;
      if (sidebarWidth !== undefined) payload.sidebar_width = sidebarWidth;
      if (contextWidth !== undefined) payload.context_width = contextWidth;
    }
    emit("layout_changed", payload);
  }

  function safeStep(name, fn) {
    try {
      fn();
    } catch (err) {
      reportError(name, err);
    }
  }

  function nativeMenuAllowed(target) {
    if (!target || typeof target.closest !== "function") return false;
    return Boolean(
      target.closest(
        "input, textarea, select, [contenteditable='true'], [contenteditable=''], [contenteditable='plaintext-only']"
      )
    );
  }

  // Keep the WebView from showing its own Back/Forward/Stop/Reload menu.
  // The app provides its own context menus; the native Reload would reset the
  // page while the engine keeps running.
  function installNativeMenuGuard() {
    document.addEventListener(
      "contextmenu",
      function (event) {
        if (nativeMenuAllowed(event && event.target)) return;
        if (event && typeof event.preventDefault === "function") event.preventDefault();
      },
      true
    );
    document.addEventListener(
      "keydown",
      function (event) {
        if (!event) return;
        const key = typeof event.key === "string" ? event.key : "";
        const reloadShortcut =
          key === "F5" || ((event.ctrlKey || event.metaKey) && key.toLowerCase() === "r");
        if (!reloadShortcut) return;
        if (typeof event.preventDefault === "function") event.preventDefault();
        if (typeof event.stopPropagation === "function") event.stopPropagation();
      },
      true
    );
  }

  function init() {
    if (state.initialized) return;
    state.initialized = true;

    safeStep("init.nativeMenuGuard", installNativeMenuGuard);
    safeStep("init.bridge", installBridgeEnrichment);

    const layoutState = getLayoutState();
    if (layoutState) {
      state.activeServerId = asId(layoutState.activeServerId);
      state.activeChannelId = asId(layoutState.activeChannelId);
    }

    document.addEventListener("zirc:bridge-in", handleBridgeIn);
    document.addEventListener("zirc:bridge-out", handleBridgeOut);
    document.addEventListener("zirc:message-context-menu", handleMessageContextMenu);

    safeStep("init.chat", function () {
      state.chatView = initChatView();
    });
    safeStep("init.appearance", function () {
      applyDensityClass(state.density);
      applyScale(state.scale);
      installThemeMediaListener();
      const i18n = window.zircI18n;
      if (i18n && typeof i18n.getLocale === "function") {
        state.language = i18n.getLocale();
      }
    });
    safeStep("init.i18n", function () {
      document.addEventListener("zirc:locale-changed", function () {
        renderChatHeader();
        applyEmptyState();
        if (state.headerTopicPopover) populateTopicPopover(state.headerTopicPopover);
        if (document.getElementById("zirc-help-popover") && state.helpPopoverBody !== null) {
          renderHelpPopover(state.helpPopoverBody);
        }
        const entries = state.notices.slice();
        for (let i = 0; i < entries.length; i += 1) refreshNoticeEntry(entries[i]);
        renderNoticeStack();
      });
    });
    safeStep("init.shortcuts", installShortcuts);
    safeStep("init.composerConversation", function () {
      const active = activeIds();
      syncComposerConversation(active.serverId, active.channelId);
    });
    safeStep("init.composerHeight", installComposerHeightSync);
    safeStep("init.onboarding", maybeMountOnboarding);
    safeStep("init.focus", function () {
      if (typeof window.addEventListener === "function") {
        window.addEventListener("focus", function () {
          maybeMarkActiveChannelRead();
        });
      }
    });
    safeStep("init.layout", emitInitialLayout);
    safeStep("init.header", function () {
      bindHeaderEvents();
      renderChatHeader();
    });
    safeStep("init.emptyState", function () {
      bindEmptyState();
      applyEmptyState();
    });
    safeStep("init.uiStateLifecycle", function () {
      if (typeof window.addEventListener === "function") {
        window.addEventListener("pagehide", flushUiState);
      }
    });
  }

  function flushUiState() {
    const composer = composerApi();
    if (composer && typeof composer.flushDraftChanges === "function") {
      composer.flushDraftChanges();
    }
    emitUiStateNow();
  }

  window.zircFlushUiState = flushUiState;

  function applyLanguage(lang) {
    const i18n = window.zircI18n;
    const next =
      i18n && typeof i18n.setLocale === "function"
        ? i18n.setLocale(lang)
        : String(lang || "").toLowerCase().indexOf("en") === 0
          ? "en"
          : "pl";
    state.language = next;
    if (!i18n) document.documentElement.setAttribute("lang", next);
    return next;
  }

  function setLanguage(lang) {
    const next = applyLanguage(lang);
    emit("update_config", { general: { language: next } });
    return next;
  }

  function getLanguage() {
    const i18n = window.zircI18n;
    if (i18n && typeof i18n.getLocale === "function") return i18n.getLocale();
    return state.language;
  }

  // Command helpers for network menus/notices (wired further in TASK-04.02).
  window.zircCommands = Object.freeze({
    setLanguage: setLanguage,
    getLanguage: getLanguage,
    connectServer: connectServer,
    disconnectServer: disconnectServer,
    exportChannel: exportChannel,
    openSettings: openSettings,
    markAllRead: markAllRead,
    markChannelRead: markChannelRead,
    selectNetworkByIndex: selectNetworkByIndex,
    setSystemEventsMode: setSystemEventsMode,
    getSystemEventsMode: getSystemEventsMode,
    getServerProfile: serverProfileForModal,
    listServerProfiles: serverProfilesForModal,
  });

  // Session-only appearance API (persisted via config in TASK-09.02).
  window.zircAppearance = Object.freeze({
    setLocale: applyLanguage,
    getLocale: getLanguage,
    setDensity: setDensity,
    getDensity: function () {
      return state.density;
    },
    setZoom: setZoom,
    resetZoom: resetZoom,
    applyScale: applyScale,
    getScale: function () {
      return state.scale;
    },
    applyTheme: applyTheme,
    setTheme: setTheme,
    getTheme: function () {
      return state.theme;
    },
    getResolvedTheme: function () {
      return state.resolvedTheme;
    },
    setSystemEventsMode: setSystemEventsMode,
    getSystemEventsMode: getSystemEventsMode,
  });

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", init);
  } else {
    init();
  }
})();
