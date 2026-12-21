/**
 * Network creation/editing modal for zirc (TASK-08.01).
 *
 * Exposes `window.zircNetworkModal = { openAdd, openEdit, close, isOpen }`.
 * Uses only safe DOM APIs (textContent/createElement), validates fields live, traps focus,
 * closes on Esc / Cancel / pristine backdrop click, and restores focus.
 */
(function () {
  "use strict";

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }

  const MODAL_TITLE_ID = "zirc-network-title";
  const DEFAULT_PORT = 6697;
  const DEFAULT_BYTE_LIMIT = 400;
  const NICK_MAX_LEN = 30;
  const IDENT_MAX_LEN = 32;
  const REALNAME_MAX_LEN = 256;
  const HOST_MAX_LEN = 255;
  const PERFORM_MAX_LEN = 512;
  const CHANNEL_MAX_LEN = 200;

  let active = null;
  let idCounter = 0;

  function nextId(prefix) {
    idCounter += 1;
    return prefix + "-" + String(idCounter);
  }

  function clearNode(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function createEl(tag, className, attrs) {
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
    const el = document.getElementById("live-announcer");
    if (!el) return;
    el.textContent = message;
  }

  function onboardingPresets() {
    const onboarding = window.zircOnboarding;
    if (onboarding && Array.isArray(onboarding.PRESETS)) {
      return onboarding.PRESETS;
    }
    return [];
  }

  function commandApi() {
    return window.zircCommands && typeof window.zircCommands === "object"
      ? window.zircCommands
      : null;
  }

  function lookupProfile(serverId) {
    const api = commandApi();
    if (!api || typeof api.getServerProfile !== "function") return null;
    try {
      const profile = api.getServerProfile(serverId);
      return profile && typeof profile === "object" ? profile : null;
    } catch (_err) {
      return null;
    }
  }

  function existingProfileIds() {
    const api = commandApi();
    if (!api || typeof api.listServerProfiles !== "function") return [];
    try {
      const list = api.listServerProfiles();
      if (!Array.isArray(list)) return [];
      return list
        .map(function (item) {
          return item && typeof item.profile_id === "string" ? item.profile_id : "";
        })
        .filter(Boolean);
    } catch (_err) {
      return [];
    }
  }

  function asStringArray(value) {
    if (!Array.isArray(value)) return [];
    return value.filter(function (item) {
      return typeof item === "string" && item.trim().length > 0;
    });
  }

  function slugify(value) {
    const text = String(value || "")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "");
    return text.length > 0 ? text.slice(0, 48) : "network";
  }

  function generateProfileId(name, host) {
    const base = slugify(name || host);
    const used = new Set(existingProfileIds());
    if (!used.has(base)) return base;
    let n = 2;
    while (used.has(base + "-" + n)) n += 1;
    return base + "-" + n;
  }

  // -------------------------------------------------------------------------
  // Validation helpers (shared rules with onboarding/backend)
  // -------------------------------------------------------------------------

  function hasControl(value) {
    return /[\u0000-\u001F\u007F]/.test(value);
  }

  function hasWhitespaceOrControl(value) {
    return /[\s\u0000-\u001F\u007F]/.test(value);
  }

  function validateHost(value) {
    const v = String(value || "").trim();
    if (v.length === 0) return t("network.validation.host_required");
    if (v.length > HOST_MAX_LEN) return t("network.validation.host_too_long");
    if (hasWhitespaceOrControl(v)) return t("network.validation.host_invalid");
    return "";
  }

  function validatePort(value) {
    const v = String(value || "").trim();
    if (!/^\d+$/.test(v)) return t("network.validation.port_range");
    const parsed = Number.parseInt(v, 10);
    if (!Number.isFinite(parsed) || parsed < 1 || parsed > 65535) {
      return t("network.validation.port_range");
    }
    return "";
  }

  function validateNick(value, label) {
    const v = String(value || "").trim();
    if (v.length === 0) return t("network.validation.nick_required", { label: label });
    if (v.length > NICK_MAX_LEN) return t("network.validation.nick_too_long", { max: NICK_MAX_LEN });
    if (hasWhitespaceOrControl(v)) return t("network.validation.nick_invalid");
    if (/^[*?!@#&:]/.test(v)) return t("network.validation.nick_bad_start");
    if (!/^[A-Za-z\[\]\\`_^{|}-][A-Za-z0-9\-\[\]\\`_^{|}]*$/.test(v)) {
      return t("network.validation.nick_bad_chars");
    }
    return "";
  }

  function validateIdent(value) {
    const v = String(value || "").trim();
    if (v.length === 0) return "";
    if (v.length > IDENT_MAX_LEN) return t("network.validation.ident_too_long", { max: IDENT_MAX_LEN });
    if (v.indexOf("@") >= 0) return t("network.validation.ident_at");
    if (hasWhitespaceOrControl(v)) return t("network.validation.ident_invalid");
    return "";
  }

  function validateRealname(value) {
    const v = String(value || "");
    if (v.length > REALNAME_MAX_LEN) return t("network.validation.realname_too_long", { max: REALNAME_MAX_LEN });
    if (hasControl(v)) return t("network.validation.realname_control");
    return "";
  }

  function validateSecret(value) {
    const v = String(value || "");
    if (v.length > 1024) return t("network.validation.secret_too_long");
    if (v.indexOf("\r") >= 0 || v.indexOf("\n") >= 0 || v.indexOf("\u0000") >= 0) {
      return t("network.validation.secret_control");
    }
    return "";
  }

  function validateAltNick(value) {
    const v = String(value || "").trim();
    if (v.length === 0) return t("network.validation.alt_nick_required");
    return validateNick(v, t("network.validation.alt_nick_label"));
  }

  function validatePerform(value) {
    const v = String(value || "").trim();
    if (v.length === 0) return t("network.validation.perform_required");
    if (v.length > PERFORM_MAX_LEN) return t("network.validation.perform_too_long");
    if (hasControl(v)) return t("network.validation.perform_control");
    return "";
  }

  function validateChannelRow(channel, key) {
    const ch = String(channel || "").trim();
    if (ch.length === 0) return t("network.validation.channel_required");
    if (ch.length > CHANNEL_MAX_LEN) return t("network.validation.channel_too_long");
    if (hasWhitespaceOrControl(ch)) return t("network.validation.channel_invalid");
    if (ch.indexOf(":") >= 0) return t("network.validation.channel_colon");
    if (!/^[#&+!][^\s:]+$/.test(ch)) return t("network.validation.channel_prefix");
    const k = String(key || "");
    if (k.length > 0) {
      if (k.length > 256) return t("network.validation.channel_key_too_long");
      if (hasWhitespaceOrControl(k) || k.indexOf(":") >= 0) {
        return t("network.validation.channel_key_invalid");
      }
    }
    return "";
  }

  function validateByteLimit(value) {
    const v = String(value || "").trim();
    if (!/^\d+$/.test(v)) return t("network.validation.byte_limit_range");
    const parsed = Number.parseInt(v, 10);
    if (!Number.isFinite(parsed) || parsed < 1 || parsed > 4096) {
      return t("network.validation.byte_limit_range");
    }
    return "";
  }

  function parseProxyHostPort(value) {
    const raw = String(value || "").trim();
    if (raw.length === 0) return { error: t("network.validation.proxy_format") };
    let host = "";
    let portText = "";
    if (raw.charAt(0) === "[") {
      const end = raw.indexOf("]");
      if (end < 0 || raw.charAt(end + 1) !== ":") {
        return { error: t("network.validation.proxy_ipv6_hostport") };
      }
      host = raw.slice(1, end);
      portText = raw.slice(end + 2);
    } else {
      const colon = raw.lastIndexOf(":");
      if (colon <= 0) return { error: t("network.validation.proxy_format") };
      host = raw.slice(0, colon);
      portText = raw.slice(colon + 1);
      if (host.indexOf(":") >= 0) {
        return { error: t("network.validation.proxy_ipv6_format") };
      }
    }
    if (host.length === 0 || hasWhitespaceOrControl(host)) {
      return { error: t("network.validation.proxy_host_invalid") };
    }
    if (!/^\d+$/.test(portText.trim())) {
      return { error: t("network.validation.proxy_port_range") };
    }
    const port = Number.parseInt(portText.trim(), 10);
    if (!Number.isFinite(port) || port < 1 || port > 65535) {
      return { error: t("network.validation.proxy_port_range") };
    }
    return { host: host, port: port, error: "" };
  }

  // -------------------------------------------------------------------------
  // Focus helpers
  // -------------------------------------------------------------------------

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

  // -------------------------------------------------------------------------
  // Modal construction
  // -------------------------------------------------------------------------

  function createDraft(profile, serverId) {
    const p = profile && typeof profile === "object" ? profile : {};
    const authFromProfile = (function () {
      const mech = typeof p.sasl_mechanism === "string" ? p.sasl_mechanism.toUpperCase() : "";
      if (mech === "EXTERNAL") return "sasl_external";
      if (mech === "PLAIN") return "sasl_plain";
      if (p.has_server_password === true) return "server_password";
      return "none";
    })();
    return {
      isEdit: Boolean(profile),
      serverId: p.server_id !== undefined && p.server_id !== null ? p.server_id : serverId,
      profileId: typeof p.profile_id === "string" ? p.profile_id : "",
      name: typeof p.name === "string" ? p.name : "",
      host: typeof p.host === "string" ? p.host : "",
      port: p.port !== undefined && p.port !== null ? p.port : DEFAULT_PORT,
      tls: p.tls !== false,
      nick: typeof p.nick === "string" ? p.nick : "",
      altNicks: asStringArray(p.alt_nicks),
      username: typeof p.username === "string" ? p.username : "",
      realname: typeof p.realname === "string" ? p.realname : "",
      authMethod: authFromProfile,
      serverPassword: "",
      saslUsername: typeof p.sasl_username === "string" ? p.sasl_username : "",
      saslPassword: "",
      hasSaslPassword: Boolean(p.has_sasl_password),
      hasServerPassword: Boolean(p.has_server_password),
      autoconnect: Boolean(p.autoconnect),
      reconnect: p.reconnect !== false,
      autoJoin: Array.isArray(p.auto_join)
        ? p.auto_join
            .filter(function (entry) {
              return typeof entry === "string" && entry.trim().length > 0;
            })
            .map(function (entry) {
              return { channel: entry.replace(/:.*$/, "").trim(), key: "" };
            })
        : [],
      perform: asStringArray(p.perform),
      proxyEnabled: Boolean(
        p.proxy_host && typeof p.proxy_host === "string" && p.proxy_host.length > 0
      ),
      proxyKind: typeof p.proxy_kind === "string" && p.proxy_kind ? p.proxy_kind : "socks5",
      proxyHostPort:
        p.proxy_host && typeof p.proxy_host === "string"
          ? p.proxy_host + ":" + String(p.proxy_port || 1080)
          : "",
      encoding: typeof p.encoding === "string" && p.encoding ? p.encoding : "utf-8",
      byteLimit:
        typeof p.byte_limit === "number" && p.byte_limit >= 1 && p.byte_limit <= 4096
          ? Math.floor(p.byte_limit)
          : DEFAULT_BYTE_LIMIT,
    };
  }

  function buildModal(draft, options) {
    const state = {
      draft: draft,
      dirty: false,
      submitted: false,
      touched: {},
      bindings: [],
      controls: {},
      altRows: [],
      autoJoinRows: [],
      performRows: [],
      previousFocus: options && options.trigger ? options.trigger : document.activeElement,
      fallbackFocusId: draft.isEdit ? "btn-server-menu" : "btn-add-server",
      keydownHandler: null,
      focusInHandler: null,
      tlsWarningEl: null,
      authBlocks: {},
      proxyBlock: null,
      presetCards: [],
      saveButton: null,
    };

    const root = createEl("div", "zirc-modal-backdrop");
    root.setAttribute("data-zirc-network-modal", "true");
    const modal = createEl("div", "zirc-modal zirc-network-modal", {
      role: "dialog",
      "aria-modal": "true",
      "aria-labelledby": MODAL_TITLE_ID,
      tabindex: "-1",
    });
    root.appendChild(modal);

    const header = createEl("div", "zirc-network-header");
    const heading = createEl("h2", "zirc-network-title", { id: MODAL_TITLE_ID });
    // i18n: TASK-10.01
    heading.textContent = draft.isEdit ? t("network.title.edit") : t("network.title.add");
    header.appendChild(heading);
    const subtitle = createEl("p", "zirc-network-subtitle");
    // i18n: TASK-10.01
    subtitle.textContent = t("network.subtitle");
    header.appendChild(subtitle);
    const closeBtn = createEl("button", "zirc-icon-btn zirc-network-close", {
      type: "button",
      "aria-label": t("network.close_aria"),
      title: t("common.close_esc"),
    });
    // i18n: TASK-10.01
    closeBtn.textContent = "\u00d7";
    header.appendChild(closeBtn);
    modal.appendChild(header);

    const form = createEl("form", "zirc-network-form", { novalidate: true });
    modal.appendChild(form);

    function registerBinding(key, input, errorEl, validateFn, extraDescribedBy) {
      const binding = {
        key: key,
        input: input,
        errorEl: errorEl,
        validate: validateFn,
        baseDescribedBy: extraDescribedBy || "",
      };
      state.bindings.push(binding);
      state.controls[key] = binding;
      const markTouched = function () {
        state.dirty = true;
        state.touched[key] = true;
        updateValidation();
      };
      input.addEventListener("input", markTouched);
      input.addEventListener("change", markTouched);
      return binding;
    }

    function makeField(opts) {
      const id = opts.id || nextId("zirc-net-field");
      const errorId = id + "-error";
      const hintId = opts.hint ? id + "-hint" : "";
      const wrap = createEl("div", "zirc-field" + (opts.wide ? " is-wide" : ""));
      const label = createEl("label", "zirc-field-label", { for: id });
      label.textContent = opts.label;
      wrap.appendChild(label);
      let input;
      if (opts.multiline) {
        input = createEl("textarea", "zirc-input zirc-textarea", { id: id, rows: "3" });
      } else {
        input = createEl("input", "zirc-input", { id: id, type: opts.type || "text" });
      }
      if (opts.type === "password" || opts.type === "number") {
        input.setAttribute("autocomplete", opts.type === "password" ? "new-password" : "off");
      } else {
        input.setAttribute("autocomplete", "off");
      }
      if (opts.spellcheck === false) input.setAttribute("spellcheck", "false");
      if (opts.placeholder) input.setAttribute("placeholder", opts.placeholder);
      if (opts.maxLength) input.setAttribute("maxlength", String(opts.maxLength));
      if (opts.inputMode) input.setAttribute("inputmode", opts.inputMode);
      if (opts.min !== undefined) input.setAttribute("min", String(opts.min));
      if (opts.max !== undefined) input.setAttribute("max", String(opts.max));
      if (opts.value !== undefined && opts.value !== null) input.value = String(opts.value);
      if (opts.hidden) {
        wrap.hidden = true;
      }
      wrap.appendChild(input);
      if (opts.hint) {
        const hint = createEl("p", "zirc-field-hint", { id: hintId });
        hint.textContent = opts.hint;
        wrap.appendChild(hint);
      }
      const errorEl = createEl("p", "zirc-field-error", { id: errorId, role: "alert" });
      errorEl.hidden = true;
      wrap.appendChild(errorEl);
      const describedBy = [hintId, errorId].filter(Boolean).join(" ");
      input.setAttribute("aria-describedby", describedBy);
      return { wrap: wrap, input: input, errorEl: errorEl, errorId: errorId, hintId: hintId };
    }

    function makeSection(title) {
      const section = createEl("fieldset", "zirc-network-section");
      const legend = createEl("legend", "zirc-network-section-title");
      legend.textContent = title;
      section.appendChild(legend);
      const grid = createEl("div", "zirc-network-grid");
      section.appendChild(grid);
      return { section: section, grid: grid };
    }

    function makeCheckboxRow(labelText, inputId, checked, disabled) {
      const row = createEl("label", "zirc-checkbox-row");
      const input = createEl("input", "zirc-checkbox", { type: "checkbox", id: inputId });
      input.checked = Boolean(checked);
      if (disabled) input.disabled = true;
      const span = createEl("span", "zirc-checkbox-label");
      span.textContent = labelText;
      row.appendChild(input);
      row.appendChild(span);
      return { row: row, input: input };
    }

    // -----------------------------------------------------------------------
    // 1. Basic section (presets + connection)
    // -----------------------------------------------------------------------
    const basic = makeSection(t("network.section.basic"));
    const presetWrap = createEl("div", "zirc-preset-list", {
      role: "group",
      "aria-label": t("network.presets_aria"),
    });
    const presets = onboardingPresets();
    presets.forEach(function (preset) {
      const card = createEl("button", "zirc-preset-card", {
        type: "button",
        "aria-pressed": "false",
      });
      card.setAttribute("data-preset", preset.id);
      const name = createEl("span", "zirc-preset-name");
      name.textContent = preset.name || preset.label || preset.id;
      const meta = createEl("span", "zirc-preset-meta");
      meta.textContent =
        preset.host + ":" + String(preset.port) + (preset.tls ? " · TLS" : "");
      card.appendChild(name);
      card.appendChild(meta);
      card.addEventListener("click", function () {
        state.dirty = true;
        state.controls.host.input.value = preset.host;
        state.controls.port.input.value = String(preset.port);
        state.controls.tls.input.checked = Boolean(preset.tls);
        if (preset.name) state.controls.name.input.value = preset.name;
        markupActivePreset(card);
        syncTlsVisibility();
        state.touched.host = true;
        state.touched.port = true;
        updateValidation();
      });
      state.presetCards.push(card);
      presetWrap.appendChild(card);
    });
    if (presetWrap.childNodes.length > 0) {
      const presetFull = createEl("div", "zirc-field is-wide");
      const presetLabel = createEl("span", "zirc-field-label");
      presetLabel.textContent = t("network.presets_label");
      presetFull.appendChild(presetLabel);
      presetFull.appendChild(presetWrap);
      basic.grid.appendChild(presetFull);
    }

    const nameField = makeField({
      id: "zirc-net-name",
      label: t("network.field.name_label"),
      value: draft.name,
      placeholder: t("network.field.name_placeholder"),
      maxLength: 128,
      wide: true,
      hint: t("network.field.name_hint"),
    });
    basic.grid.appendChild(nameField.wrap);
    registerBinding("name", nameField.input, nameField.errorEl, function () {
      return "";
    }, nameField.hintId);

    const hostField = makeField({
      id: "zirc-net-host",
      label: t("network.field.host_label"),
      value: draft.host,
      placeholder: t("network.field.host_placeholder"),
      maxLength: HOST_MAX_LEN,
      spellcheck: false,
      wide: true,
    });
    basic.grid.appendChild(hostField.wrap);
    registerBinding("host", hostField.input, hostField.errorEl, function (value) {
      return validateHost(value);
    }, hostField.hintId);

    const portField = makeField({
      id: "zirc-net-port",
      label: t("network.field.port_label"),
      type: "number",
      value: draft.port,
      min: 1,
      max: 65535,
      inputMode: "numeric",
      hint: t("network.field.port_hint"),
    });
    basic.grid.appendChild(portField.wrap);
    registerBinding("port", portField.input, portField.errorEl, function (value) {
      return validatePort(value);
    }, portField.hintId);

    const tlsRow = makeCheckboxRow(t("network.field.tls"), "zirc-net-tls", draft.tls, false);
    const tlsField = createEl("div", "zirc-field");
    tlsField.appendChild(tlsRow.row);
    basic.grid.appendChild(tlsField);
    state.controls.tls = { input: tlsRow.input };

    const policyField = makeField({
      id: "zirc-net-tls-policy",
      label: t("network.field.tls_policy_label"),
      value: "verify",
    });
    const policySelect = createEl("select", "zirc-input zirc-select", {
      id: "zirc-net-tls-policy",
      autocomplete: "off",
    });
    const optVerify = createEl("option", "", { value: "verify" });
    optVerify.textContent = t("network.field.tls_policy.verify");
    const optUnverified = createEl("option", "", { value: "unverified" });
    optUnverified.textContent = t("network.field.tls_policy.unverified");
    optUnverified.disabled = true;
    policySelect.appendChild(optVerify);
    policySelect.appendChild(optUnverified);
    policyField.wrap.replaceChild(policySelect, policyField.wrap.querySelector("input"));
    basic.grid.appendChild(policyField.wrap);
    registerBinding("tlsPolicy", policySelect, policyField.errorEl, function (value) {
      if (String(value) === "unverified") {
        return t("network.field.tls_policy_unverified_error");
      }
      return "";
    }, policyField.hintId);
    policySelect.value = "verify";

    const tlsWarning = createEl("p", "zirc-network-warning", { role: "note" });
    tlsWarning.textContent = t("network.tls_warning");
    state.tlsWarningEl = tlsWarning;
    basic.grid.appendChild(tlsWarning);
    tlsRow.input.addEventListener("change", function () {
      state.dirty = true;
      syncTlsVisibility();
    });
    function syncTlsVisibility() {
      if (state.tlsWarningEl) state.tlsWarningEl.hidden = !state.controls.tls.input.checked;
    }
    syncTlsVisibility();
    form.appendChild(basic.section);

    // -----------------------------------------------------------------------
    // 2. Identity section
    // -----------------------------------------------------------------------
    const identity = makeSection(t("network.section.identity"));
    const nickField = makeField({
      id: "zirc-net-nick",
      label: t("network.field.nick_label"),
      value: draft.nick,
      placeholder: t("network.field.nick_placeholder"),
      maxLength: NICK_MAX_LEN,
      spellcheck: false,
      hint: t("network.field.nick_hint"),
    });
    identity.grid.appendChild(nickField.wrap);
    registerBinding("nick", nickField.input, nickField.errorEl, function (value) {
      return validateNick(value, t("network.field.nick_label"));
    }, nickField.hintId);

    const identField = makeField({
      id: "zirc-net-username",
      label: t("network.field.username_label"),
      value: draft.username,
      placeholder: t("network.field.username_placeholder"),
      maxLength: IDENT_MAX_LEN,
      spellcheck: false,
      hint: t("network.field.username_hint"),
    });
    identity.grid.appendChild(identField.wrap);
    registerBinding("username", identField.input, identField.errorEl, function (value) {
      return validateIdent(value);
    }, identField.hintId);

    const realnameField = makeField({
      id: "zirc-net-realname",
      label: t("network.field.realname_label"),
      value: draft.realname,
      placeholder: t("network.field.realname_placeholder"),
      maxLength: REALNAME_MAX_LEN,
      spellcheck: false,
      hint: t("network.field.realname_hint"),
    });
    identity.grid.appendChild(realnameField.wrap);
    registerBinding("realname", realnameField.input, realnameField.errorEl, function (value) {
      return validateRealname(value);
    }, realnameField.hintId);

    // Alt nick list editor
    const altListWrap = createEl("div", "zirc-field is-wide");
    const altListLabel = createEl("span", "zirc-field-label");
    altListLabel.textContent = t("network.alt.label");
    altListWrap.appendChild(altListLabel);
    const altListEditor = createEl("div", "zirc-list-editor");
    altListWrap.appendChild(altListEditor);
    const addAltBtn = createEl("button", "zirc-btn-secondary zirc-list-add", { type: "button" });
    addAltBtn.textContent = t("network.alt.add");
    altListWrap.appendChild(addAltBtn);
    identity.grid.appendChild(altListWrap);

    function addAltRow(value) {
      const row = createEl("div", "zirc-list-item");
      const id = nextId("zirc-net-alt");
      const input = createEl("input", "zirc-input zirc-list-field", {
        id: id,
        type: "text",
        placeholder: t("network.alt.placeholder"),
        "aria-label": t("network.alt.aria"),
        maxlength: String(NICK_MAX_LEN),
        autocomplete: "off",
        spellcheck: "false",
      });
      input.value = typeof value === "string" ? value : "";
      const removeBtn = createEl("button", "zirc-icon-btn zirc-list-remove", {
        type: "button",
        "aria-label": t("network.alt.remove_aria"),
        title: t("common.delete"),
      });
      removeBtn.textContent = "\u00d7";
      const errorEl = createEl("p", "zirc-field-error", { id: id + "-error", role: "alert" });
      errorEl.hidden = true;
      input.setAttribute("aria-describedby", id + "-error");
      const entry = {
        key: id,
        input: input,
        errorEl: errorEl,
        row: row,
      };
      row.appendChild(input);
      row.appendChild(removeBtn);
      row.appendChild(errorEl);
      altListEditor.appendChild(row);
      state.altRows.push(entry);
      entry.binding = registerBinding(id, input, errorEl, function (v) {
        return validateAltNick(v);
      }, "");
      removeBtn.addEventListener("click", function () {
        state.dirty = true;
        state.touched[id] = true;
        removeRow(altListEditor, row, state.altRows, entry, state.bindings, state.controls);
        updateValidation();
      });
      updateValidation();
      return entry;
    }
    addAltBtn.addEventListener("click", function () {
      state.dirty = true;
      const entry = addAltRow("");
      safeFocus(entry.input);
    });
    draft.altNicks.forEach(function (nick) {
      addAltRow(nick);
    });

    form.appendChild(identity.section);

    // -----------------------------------------------------------------------
    // 3. Authentication section
    // -----------------------------------------------------------------------
    const auth = makeSection(t("network.section.auth"));
    const authMethodField = makeField({
      id: "zirc-net-auth-method",
      label: t("network.auth.method_label"),
      wide: true,
    });
    const authSelect = createEl("select", "zirc-input zirc-select", {
      id: "zirc-net-auth-method",
      autocomplete: "off",
    });
    [
      ["none", t("network.auth.none")],
      ["server_password", t("network.auth.server_password")],
      ["sasl_plain", t("network.auth.sasl_plain")],
      ["sasl_external", t("network.auth.sasl_external")],
    ].forEach(function (pair) {
      const option = createEl("option", "", { value: pair[0] });
      option.textContent = pair[1];
      authSelect.appendChild(option);
    });
    authSelect.value = draft.authMethod;
    authMethodField.wrap.replaceChild(authSelect, authMethodField.wrap.querySelector("input"));
    auth.grid.appendChild(authMethodField.wrap);
    registerBinding("authMethod", authSelect, authMethodField.errorEl, function () {
      return "";
    }, authMethodField.hintId);

    const serverPasswordField = makeField({
      id: "zirc-net-server-password",
      label: t("network.auth.server_password_label"),
      type: "password",
      value: "",
      wide: true,
      placeholder: draft.hasServerPassword
        ? t("network.auth.masked_placeholder")
        : t("network.auth.server_password_placeholder"),
      hint: t("network.auth.server_password_hint"),
    });
    auth.grid.appendChild(serverPasswordField.wrap);
    registerBinding("serverPassword", serverPasswordField.input, serverPasswordField.errorEl, function (value) {
      const v = String(value || "");
      if (v.length === 0) {
        if (!draft.hasServerPassword) return t("network.validation.server_password_required");
        return "";
      }
      return validateSecret(v);
    }, serverPasswordField.hintId);

    const saslUsernameField = makeField({
      id: "zirc-net-sasl-username",
      label: t("network.auth.sasl_username_label"),
      value: draft.saslUsername,
      placeholder: t("network.auth.sasl_username_placeholder"),
      maxLength: 128,
      spellcheck: false,
      hint: t("network.auth.sasl_username_hint"),
    });
    auth.grid.appendChild(saslUsernameField.wrap);
    registerBinding("saslUsername", saslUsernameField.input, saslUsernameField.errorEl, function (value) {
      const v = String(value || "").trim();
      if (hasWhitespaceOrControl(v)) return t("network.validation.sasl_username_invalid");
      if (activeMethod() === "sasl_plain" && v.length === 0) return t("network.validation.sasl_username_required");
      if (v.length > 256) return t("network.validation.sasl_username_too_long");
      return "";
    }, saslUsernameField.hintId);

    const saslPasswordField = makeField({
      id: "zirc-net-sasl-password",
      label: t("network.auth.sasl_password_label"),
      type: "password",
      value: "",
      placeholder: draft.hasSaslPassword
        ? t("network.auth.masked_placeholder")
        : t("network.auth.sasl_password_placeholder"),
      hint: t("network.auth.sasl_password_hint"),
    });
    auth.grid.appendChild(saslPasswordField.wrap);
    registerBinding("saslPassword", saslPasswordField.input, saslPasswordField.errorEl, function (value) {
      if (activeMethod() !== "sasl_plain") return "";
      const v = String(value || "");
      if (v.length === 0) {
        if (!draft.hasSaslPassword) return t("network.validation.sasl_password_required");
        return "";
      }
      return validateSecret(v);
    }, saslPasswordField.hintId);

    const saslExternalInfo = createEl("p", "zirc-field-hint is-wide");
    saslExternalInfo.textContent = t("network.auth.sasl_external_info");
    auth.grid.appendChild(saslExternalInfo);

    function activeMethod() {
      return String(authSelect.value || "none");
    }
    function syncAuthVisibility() {
      const method = activeMethod();
      serverPasswordField.wrap.hidden = method !== "server_password";
      saslUsernameField.wrap.hidden = method !== "sasl_plain" && method !== "sasl_external";
      saslPasswordField.wrap.hidden = method !== "sasl_plain";
      saslExternalInfo.hidden = method !== "sasl_external";
    }
    authSelect.addEventListener("change", function () {
      state.dirty = true;
      state.touched.authMethod = true;
      syncAuthVisibility();
      updateValidation();
    });
    syncAuthVisibility();
    form.appendChild(auth.section);

    // -----------------------------------------------------------------------
    // 4. Automation section
    // -----------------------------------------------------------------------
    const automation = makeSection(t("network.section.automation"));
    const autoConnectRow = makeCheckboxRow(
      t("network.auto.autoconnect"),
      "zirc-net-autoconnect",
      draft.autoconnect,
      false
    );
    const autoConnectField = createEl("div", "zirc-field");
    autoConnectField.appendChild(autoConnectRow.row);
    automation.grid.appendChild(autoConnectField);
    state.controls.autoconnect = { input: autoConnectRow.input };
    autoConnectRow.input.addEventListener("change", function () {
      state.dirty = true;
    });

    const reconnectRow = makeCheckboxRow(
      t("network.auto.reconnect"),
      "zirc-net-reconnect",
      draft.reconnect,
      false
    );
    const reconnectField = createEl("div", "zirc-field");
    reconnectField.appendChild(reconnectRow.row);
    const reconnectHint = createEl("p", "zirc-field-hint");
    reconnectHint.textContent = t("network.auto.reconnect_hint");
    reconnectField.appendChild(reconnectHint);
    automation.grid.appendChild(reconnectField);
    state.controls.reconnect = { input: reconnectRow.input };
    reconnectRow.input.addEventListener("change", function () {
      state.dirty = true;
    });

    // Auto-join list
    const autoJoinWrap = createEl("div", "zirc-field is-wide");
    const autoJoinLabel = createEl("span", "zirc-field-label");
    autoJoinLabel.textContent = t("network.auto.autojoin_label");
    autoJoinWrap.appendChild(autoJoinLabel);
    const autoJoinEditor = createEl("div", "zirc-list-editor");
    autoJoinWrap.appendChild(autoJoinEditor);
    const addAutoJoinBtn = createEl("button", "zirc-btn-secondary zirc-list-add", { type: "button" });
    addAutoJoinBtn.textContent = t("network.auto.autojoin_add");
    autoJoinWrap.appendChild(addAutoJoinBtn);
    const autoJoinHint = createEl("p", "zirc-field-hint");
    autoJoinHint.textContent = t("network.auto.autojoin_hint");
    autoJoinWrap.appendChild(autoJoinHint);
    automation.grid.appendChild(autoJoinWrap);

    function addAutoJoinRow(entry) {
      entry = entry || { channel: "", key: "" };
      const row = createEl("div", "zirc-list-item");
      const baseId = nextId("zirc-net-autojoin");
      const channelInput = createEl("input", "zirc-input zirc-list-field", {
        id: baseId + "-channel",
        type: "text",
        placeholder: t("network.auto.channel_placeholder"),
        "aria-label": t("network.auto.channel_aria"),
        maxlength: String(CHANNEL_MAX_LEN),
        autocomplete: "off",
        spellcheck: "false",
      });
      channelInput.value = entry.channel || "";
      const keyInput = createEl("input", "zirc-input zirc-list-field", {
        id: baseId + "-key",
        type: "password",
        placeholder: t("network.auto.key_placeholder"),
        "aria-label": t("network.auto.key_aria"),
        maxlength: "256",
        autocomplete: "new-password",
      });
      keyInput.value = entry.key || "";
      const removeBtn = createEl("button", "zirc-icon-btn zirc-list-remove", {
        type: "button",
        "aria-label": t("network.auto.remove_channel_aria"),
        title: t("common.delete"),
      });
      removeBtn.textContent = "\u00d7";
      const errorEl = createEl("p", "zirc-field-error", { id: baseId + "-error", role: "alert" });
      errorEl.hidden = true;
      channelInput.setAttribute("aria-describedby", baseId + "-error");
      keyInput.setAttribute("aria-describedby", baseId + "-error");
      const rowEntry = {
        key: baseId,
        channelInput: channelInput,
        keyInput: keyInput,
        errorEl: errorEl,
        row: row,
      };
      row.appendChild(channelInput);
      row.appendChild(keyInput);
      row.appendChild(removeBtn);
      row.appendChild(errorEl);
      autoJoinEditor.appendChild(row);
      state.autoJoinRows.push(rowEntry);
      const markTouched = function () {
        state.dirty = true;
        state.touched[baseId] = true;
        updateValidation();
      };
      channelInput.addEventListener("input", markTouched);
      channelInput.addEventListener("change", markTouched);
      keyInput.addEventListener("input", markTouched);
      keyInput.addEventListener("change", markTouched);
      removeBtn.addEventListener("click", function () {
        state.dirty = true;
        state.touched[baseId] = true;
        removeRow(autoJoinEditor, row, state.autoJoinRows, rowEntry, state.bindings, state.controls);
        updateValidation();
      });
      updateValidation();
      return rowEntry;
    }
    addAutoJoinBtn.addEventListener("click", function () {
      state.dirty = true;
      const row = addAutoJoinRow({ channel: "", key: "" });
      safeFocus(row.channelInput);
    });
    draft.autoJoin.forEach(function (entry) {
      addAutoJoinRow(entry);
    });

    // Perform list
    const performWrap = createEl("div", "zirc-field is-wide");
    const performLabel = createEl("span", "zirc-field-label");
    performLabel.textContent = t("network.auto.perform_label");
    performWrap.appendChild(performLabel);
    const performEditor = createEl("div", "zirc-list-editor");
    performWrap.appendChild(performEditor);
    const addPerformBtn = createEl("button", "zirc-btn-secondary zirc-list-add", { type: "button" });
    addPerformBtn.textContent = t("network.auto.perform_add");
    performWrap.appendChild(addPerformBtn);
    const performHint = createEl("p", "zirc-field-hint");
    performHint.textContent = t("network.auto.perform_hint");
    performWrap.appendChild(performHint);
    automation.grid.appendChild(performWrap);

    function addPerformRow(value) {
      const row = createEl("div", "zirc-list-item");
      const id = nextId("zirc-net-perform");
      const input = createEl("input", "zirc-input zirc-list-field", {
        id: id,
        type: "text",
        placeholder: t("network.auto.perform_placeholder"),
        "aria-label": t("network.auto.perform_aria"),
        maxlength: String(PERFORM_MAX_LEN),
        autocomplete: "off",
        spellcheck: "false",
      });
      input.value = typeof value === "string" ? value : "";
      const removeBtn = createEl("button", "zirc-icon-btn zirc-list-remove", {
        type: "button",
        "aria-label": t("network.auto.remove_perform_aria"),
        title: t("common.delete"),
      });
      removeBtn.textContent = "\u00d7";
      const errorEl = createEl("p", "zirc-field-error", { id: id + "-error", role: "alert" });
      errorEl.hidden = true;
      input.setAttribute("aria-describedby", id + "-error");
      const entry = { key: id, input: input, errorEl: errorEl, row: row };
      row.appendChild(input);
      row.appendChild(removeBtn);
      row.appendChild(errorEl);
      performEditor.appendChild(row);
      state.performRows.push(entry);
      entry.binding = registerBinding(id, input, errorEl, function (v) {
        return validatePerform(v);
      }, "");
      removeBtn.addEventListener("click", function () {
        state.dirty = true;
        state.touched[id] = true;
        removeRow(performEditor, row, state.performRows, entry, state.bindings, state.controls);
        updateValidation();
      });
      updateValidation();
      return entry;
    }
    addPerformBtn.addEventListener("click", function () {
      state.dirty = true;
      const entry = addPerformRow("");
      safeFocus(entry.input);
    });
    draft.perform.forEach(function (line) {
      addPerformRow(line);
    });
    form.appendChild(automation.section);

    // -----------------------------------------------------------------------
    // 5. Advanced section
    // -----------------------------------------------------------------------
    const advanced = makeSection(t("network.section.advanced"));
    const proxyRow = makeCheckboxRow(t("network.adv.use_proxy"), "zirc-net-proxy-enabled", draft.proxyEnabled, false);
    const proxyField = createEl("div", "zirc-field is-wide");
    proxyField.appendChild(proxyRow.row);
    const proxyBody = createEl("div", "zirc-network-grid");
    proxyField.appendChild(proxyBody);
    advanced.grid.appendChild(proxyField);
    state.controls.proxyEnabled = { input: proxyRow.input };
    proxyRow.input.addEventListener("change", function () {
      state.dirty = true;
      syncProxyVisibility();
      updateValidation();
    });

    const proxyKindField = makeField({
      id: "zirc-net-proxy-kind",
      label: t("network.adv.proxy_kind_label"),
      value: draft.proxyKind,
    });
    const proxyKindSelect = createEl("select", "zirc-input zirc-select", {
      id: "zirc-net-proxy-kind",
      autocomplete: "off",
    });
    [
      ["socks5", "SOCKS5"],
      ["http", "HTTP CONNECT"],
    ].forEach(function (pair) {
      const option = createEl("option", "", { value: pair[0] });
      option.textContent = pair[1];
      proxyKindSelect.appendChild(option);
    });
    proxyKindSelect.value = draft.proxyKind;
    proxyKindField.wrap.replaceChild(proxyKindSelect, proxyKindField.wrap.querySelector("input"));
    proxyBody.appendChild(proxyKindField.wrap);
    registerBinding("proxyKind", proxyKindSelect, proxyKindField.errorEl, function () {
      return "";
    }, proxyKindField.hintId);

    const proxyHostField = makeField({
      id: "zirc-net-proxy-host",
      label: t("network.adv.proxy_host_label"),
      value: draft.proxyHostPort,
      placeholder: t("network.adv.proxy_host_placeholder"),
      spellcheck: false,
      hint: t("network.adv.proxy_host_hint"),
    });
    proxyBody.appendChild(proxyHostField.wrap);
    registerBinding("proxyHostPort", proxyHostField.input, proxyHostField.errorEl, function (value) {
      if (!state.controls.proxyEnabled.input.checked) return "";
      const parsed = parseProxyHostPort(value);
      return parsed.error || "";
    }, proxyHostField.hintId);
    state.proxyBlock = { kind: proxyKindField.wrap, host: proxyHostField.wrap };

    function syncProxyVisibility() {
      const enabled = state.controls.proxyEnabled.input.checked;
      if (state.proxyBlock) {
        state.proxyBlock.kind.hidden = !enabled;
        state.proxyBlock.host.hidden = !enabled;
      }
    }
    syncProxyVisibility();

    const ipv6Row = makeCheckboxRow(
      t("network.adv.ipv6"),
      "zirc-net-prefer-ipv6",
      false,
      true
    );
    const ipv6Field = createEl("div", "zirc-field");
    ipv6Field.appendChild(ipv6Row.row);
    const ipv6Hint = createEl("p", "zirc-field-hint");
    ipv6Hint.textContent = t("network.adv.ipv6_hint");
    ipv6Field.appendChild(ipv6Hint);
    advanced.grid.appendChild(ipv6Field);

    const byteLimitField = makeField({
      id: "zirc-net-byte-limit",
      label: t("network.adv.byte_limit_label"),
      type: "number",
      value: draft.byteLimit,
      min: 1,
      max: 4096,
      inputMode: "numeric",
      hint: t("network.adv.byte_limit_hint"),
    });
    advanced.grid.appendChild(byteLimitField.wrap);
    registerBinding("byteLimit", byteLimitField.input, byteLimitField.errorEl, function (value) {
      return validateByteLimit(value);
    }, byteLimitField.hintId);

    const encodingField = makeField({
      id: "zirc-net-encoding",
      label: t("network.adv.encoding_label"),
      value: draft.encoding,
    });
    const encodingSelect = createEl("select", "zirc-input zirc-select", {
      id: "zirc-net-encoding",
      autocomplete: "off",
    });
    [
      ["utf-8", t("network.adv.encoding_utf8")],
      ["windows-1250", "Windows-1250"],
      ["iso-8859-2", "ISO-8859-2"],
    ].forEach(function (pair) {
      const option = createEl("option", "", { value: pair[0] });
      option.textContent = pair[1];
      encodingSelect.appendChild(option);
    });
    encodingSelect.value = draft.encoding;
    encodingField.wrap.replaceChild(encodingSelect, encodingField.wrap.querySelector("input"));
    advanced.grid.appendChild(encodingField.wrap);
    registerBinding("encoding", encodingSelect, encodingField.errorEl, function () {
      return "";
    }, encodingField.hintId);

    form.appendChild(advanced.section);

    // Actions
    const actions = createEl("div", "zirc-network-actions");
    const cancelBtn = createEl("button", "zirc-btn-secondary", { type: "button" });
    cancelBtn.textContent = t("common.cancel");
    cancelBtn.addEventListener("click", function () {
      close();
    });
    const saveBtn = createEl("button", "zirc-btn-primary", { type: "submit" });
    saveBtn.textContent = t("common.save");
    actions.appendChild(cancelBtn);
    actions.appendChild(saveBtn);
    state.saveButton = saveBtn;
    form.appendChild(actions);

    // -----------------------------------------------------------------------
    // Validation orchestration
    // -----------------------------------------------------------------------

    function activeAuthMethod() {
      return String(state.controls.authMethod.input.value || "none");
    }

    function collectErrors() {
      const errors = {};
      const method = activeAuthMethod();

      state.bindings.forEach(function (binding) {
        if (binding.input.disabled === true) return;
        if (isHiddenNode(binding.input)) return;
        const message = binding.validate(String(binding.input.value));
        if (message) errors[binding.key] = message;
      });

      state.altRows.forEach(function (row) {
        const message = validateAltNick(row.input.value);
        if (message) errors[row.key] = message;
      });
      state.autoJoinRows.forEach(function (row) {
        const message = validateChannelRow(row.channelInput.value, row.keyInput.value);
        if (message) errors[row.key] = message;
      });
      state.performRows.forEach(function (row) {
        const message = validatePerform(row.input.value);
        if (message) errors[row.key] = message;
      });

      // Auth method gating for hidden fields.
      if (method === "none") {
        delete errors.serverPassword;
        delete errors.saslUsername;
        delete errors.saslPassword;
      } else if (method === "server_password") {
        delete errors.saslUsername;
        delete errors.saslPassword;
      } else if (method === "sasl_external") {
        delete errors.serverPassword;
        delete errors.saslPassword;
      }
      if (!state.controls.proxyEnabled.input.checked) {
        delete errors.proxyHostPort;
      }
      return errors;
    }

    function paintBinding(binding, message) {
      const invalid = Boolean(message);
      if (invalid) {
        binding.input.classList.add("is-invalid");
        binding.input.setAttribute("aria-invalid", "true");
        binding.errorEl.textContent = message;
        binding.errorEl.hidden = false;
        const described = [binding.baseDescribedBy, binding.errorEl.id]
          .filter(Boolean)
          .join(" ");
        binding.input.setAttribute("aria-describedby", described);
      } else {
        binding.input.classList.remove("is-invalid");
        binding.input.removeAttribute("aria-invalid");
        binding.errorEl.textContent = "";
        binding.errorEl.hidden = true;
      }
    }

    function updateValidation() {
      if (!active || active.state !== state) return;
      const errors = collectErrors();
      state.bindings.forEach(function (binding) {
        paintBinding(binding, errors[binding.key] || "");
      });
      state.altRows.forEach(function (row) {
        const message = errors[row.key] || "";
        paintBinding(
          { input: row.input, errorEl: row.errorEl, baseDescribedBy: "", key: row.key },
          message
        );
      });
      state.autoJoinRows.forEach(function (row) {
        const message = errors[row.key] || "";
        paintBinding({ input: row.channelInput, errorEl: row.errorEl, baseDescribedBy: "" }, message);
        paintBinding({ input: row.keyInput, errorEl: row.errorEl, baseDescribedBy: "" }, message);
        if (message) {
          row.channelInput.classList.add("is-invalid");
          row.keyInput.classList.add("is-invalid");
          row.channelInput.setAttribute("aria-invalid", "true");
          row.keyInput.setAttribute("aria-invalid", "true");
          row.errorEl.textContent = message;
          row.errorEl.hidden = false;
        } else {
          row.channelInput.classList.remove("is-invalid");
          row.keyInput.classList.remove("is-invalid");
          row.channelInput.removeAttribute("aria-invalid");
          row.keyInput.removeAttribute("aria-invalid");
          row.errorEl.textContent = "";
          row.errorEl.hidden = true;
        }
      });
      state.performRows.forEach(function (row) {
        const message = errors[row.key] || "";
        paintBinding({ input: row.input, errorEl: row.errorEl, baseDescribedBy: "" }, message);
      });
      if (state.saveButton) state.saveButton.disabled = Object.keys(errors).length > 0;
    }

    function markupActivePreset(card) {
      state.presetCards.forEach(function (other) {
        const isActive = other === card;
        other.classList.toggle("is-active", isActive);
        other.setAttribute("aria-pressed", isActive ? "true" : "false");
      });
    }

    function buildConfig() {
      const host = String(hostField.input.value || "").trim();
      const port = Number.parseInt(String(portField.input.value || "").trim(), 10);
      const rawName = String(nameField.input.value || "").trim();
      const name = rawName.length > 0 ? rawName : host;
      const profileId = draft.profileId
        ? draft.profileId
        : generateProfileId(name, host);
      const method = activeAuthMethod();
      const config = {
        id: profileId,
        name: name,
        host: host,
        port: port,
        tls: Boolean(tlsRow.input.checked),
        nick: String(nickField.input.value || "").trim(),
        alt_nicks: state.altRows
          .map(function (row) {
            return String(row.input.value || "").trim();
          })
          .filter(Boolean),
        username: String(identField.input.value || "").trim(),
        realname: String(realnameField.input.value || "").trim(),
        autoconnect: Boolean(autoConnectRow.input.checked),
        reconnect: Boolean(reconnectRow.input.checked),
        perform: state.performRows
          .map(function (row) {
            return String(row.input.value || "").trim();
          })
          .filter(Boolean),
        encoding: String(encodingSelect.value || "utf-8"),
        byte_limit: Number.parseInt(String(byteLimitField.input.value || "").trim(), 10),
        auto_join: state.autoJoinRows
          .map(function (row) {
            const channel = String(row.channelInput.value || "").trim();
            const key = String(row.keyInput.value || "").trim();
            if (!channel) return "";
            return key ? channel + ":" + key : channel;
          })
          .filter(Boolean),
        proxy_enabled: Boolean(proxyRow.input.checked),
      };
      if (proxyRow.input.checked) {
        const parsed = parseProxyHostPort(proxyHostField.input.value);
        config.proxy_kind = String(proxyKindSelect.value || "socks5");
        config.proxy_host = parsed.host || "";
        config.proxy_port = parsed.port || 0;
      } else {
        config.proxy_kind = String(proxyKindSelect.value || "socks5");
        config.proxy_host = "";
        config.proxy_port = 1080;
      }

      const serverPassword = String(serverPasswordField.input.value || "");
      const saslUsername = String(saslUsernameField.input.value || "").trim();
      const saslPassword = String(saslPasswordField.input.value || "");
      if (method === "server_password") {
        config.sasl_mechanism = "";
        config.sasl_username = "";
        config.sasl_password = "";
        if (serverPassword.length > 0) config.server_password = serverPassword;
      } else if (method === "sasl_plain") {
        config.server_password = "";
        config.sasl_mechanism = "PLAIN";
        config.sasl_username = saslUsername;
        if (saslPassword.length > 0) config.sasl_password = saslPassword;
      } else if (method === "sasl_external") {
        config.server_password = "";
        config.sasl_mechanism = "EXTERNAL";
        config.sasl_username = saslUsername;
        config.sasl_password = "";
      } else {
        config.server_password = "";
        config.sasl_mechanism = "";
        config.sasl_username = "";
        config.sasl_password = "";
      }
      return config;
    }

    form.addEventListener("submit", function (event) {
      event.preventDefault();
      state.submitted = true;
      state.touched = state.touched || {};
      const errors = collectErrors();
      updateValidation();
      if (Object.keys(errors).length > 0) {
        const firstKey = Object.keys(errors)[0];
        const binding = state.controls[firstKey];
        if (binding && binding.input) safeFocus(binding.input);
        return;
      }
      const config = buildConfig();
      const payload = { config: config };
      if (draft.isEdit && draft.serverId !== undefined && draft.serverId !== null) {
        payload.server_id = draft.serverId;
      }
      emit("save_server", payload);
      announce(t("network.saved"));
      close();
    });

    // Focus trap + Escape
    state.keydownHandler = function (event) {
      if (!active || active.state !== state) return;
      if (event.key === "Escape" || event.key === "Esc") {
        if (typeof event.preventDefault === "function") event.preventDefault();
        if (typeof event.stopPropagation === "function") event.stopPropagation();
        close();
        return;
      }
      if (event.key === "Tab") {
        const items = focusableIn(modal);
        if (items.length === 0) {
          if (typeof event.preventDefault === "function") event.preventDefault();
          safeFocus(modal);
          return;
        }
        const current = document.activeElement;
        const index = items.indexOf(current);
        let nextIndex = 0;
        if (event.shiftKey) {
          nextIndex = index <= 0 ? items.length - 1 : index - 1;
        } else {
          nextIndex = index < 0 || index >= items.length - 1 ? 0 : index + 1;
        }
        if (typeof event.preventDefault === "function") event.preventDefault();
        safeFocus(items[nextIndex]);
      }
    };
    state.focusInHandler = function (event) {
      if (!active || active.state !== state) return;
      const target = event ? event.target : null;
      if (target && (target === modal || modal.contains(target))) return;
      const items = focusableIn(modal);
      if (items.length > 0) safeFocus(items[0]);
      else safeFocus(modal);
    };

    state.root = root;
    state.modal = modal;
    state.form = form;
    state.updateValidation = updateValidation;
    state.buildConfig = buildConfig;
    return state;
  }

  function removeRow(container, row, rows, entry, bindings, controls) {
    if (row && row.parentNode === container) container.removeChild(row);
    const idx = rows.indexOf(entry);
    if (idx >= 0) rows.splice(idx, 1);
    const bIdx = bindings.indexOf(entry.binding);
    if (bIdx >= 0) bindings.splice(bIdx, 1);
    if (entry.key && controls && controls[entry.key]) delete controls[entry.key];
  }

  function close(restoreFocus) {
    if (!active) return;
    const session = active;
    active = null;
    const state = session.state;
    try {
      if (state.keydownHandler) {
        document.removeEventListener("keydown", state.keydownHandler, true);
      }
      if (state.focusInHandler) {
        document.removeEventListener("focusin", state.focusInHandler, true);
      }
    } catch (_err) {
      // Best-effort listener cleanup.
    }
    if (state.root && state.root.parentNode) {
      state.root.parentNode.removeChild(state.root);
    }
    if (restoreFocus === false) return;
    const previous = state.previousFocus;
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
      target = document.getElementById(state.fallbackFocusId);
    }
    if (target) safeFocus(target);
  }

  function activateModal(state) {
    active = { state: state };
    document.body.appendChild(state.root);
    try {
      document.addEventListener("keydown", state.keydownHandler, true);
      document.addEventListener("focusin", state.focusInHandler, true);
    } catch (_err) {
      // Listener registration is best-effort in minimal DOM environments.
    }
    state.root.addEventListener("click", function (event) {
      if (event && event.target === state.root && !state.dirty) {
        close();
      }
    });
    state.updateValidation();
    const focusables = focusableIn(state.modal);
    const firstField = focusables.find(function (node) {
      const tag = String(node.tagName || "").toUpperCase();
      return tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA";
    });
    if (firstField) safeFocus(firstField);
    else if (focusables.length > 0) safeFocus(focusables[0]);
    else safeFocus(state.modal);
  }

  function snapshotDraft(state) {
    const d = state && state.draft ? state.draft : {};
    const valueOf = function (key) {
      const binding = state && state.controls ? state.controls[key] : null;
      return binding && binding.input ? binding.input.value : "";
    };
    const checkedOf = function (key) {
      const binding = state && state.controls ? state.controls[key] : null;
      return Boolean(binding && binding.input && binding.input.checked);
    };
    const portNum = Number.parseInt(String(valueOf("port") || ""), 10);
    const byteNum = Number.parseInt(String(valueOf("byteLimit") || ""), 10);
    return {
      isEdit: Boolean(d.isEdit),
      serverId: d.serverId,
      profileId: typeof d.profileId === "string" ? d.profileId : "",
      name: String(valueOf("name") || ""),
      host: String(valueOf("host") || ""),
      port:
        Number.isFinite(portNum) && portNum >= 1 && portNum <= 65535
          ? portNum
          : d.port,
      tls: checkedOf("tls"),
      nick: String(valueOf("nick") || ""),
      altNicks: (state.altRows || []).map(function (row) {
        return String(row.input.value || "");
      }),
      username: String(valueOf("username") || ""),
      realname: String(valueOf("realname") || ""),
      authMethod: String(valueOf("authMethod") || "none"),
      serverPassword: String(valueOf("serverPassword") || ""),
      saslUsername: String(valueOf("saslUsername") || ""),
      saslPassword: String(valueOf("saslPassword") || ""),
      hasSaslPassword: Boolean(d.hasSaslPassword),
      hasServerPassword: Boolean(d.hasServerPassword),
      autoconnect: checkedOf("autoconnect"),
      reconnect: checkedOf("reconnect"),
      autoJoin: (state.autoJoinRows || []).map(function (row) {
        return {
          channel: String(row.channelInput.value || ""),
          key: String(row.keyInput.value || ""),
        };
      }),
      perform: (state.performRows || []).map(function (row) {
        return String(row.input.value || "");
      }),
      proxyEnabled: checkedOf("proxyEnabled"),
      proxyKind: String(valueOf("proxyKind") || "socks5"),
      proxyHostPort: String(valueOf("proxyHostPort") || ""),
      encoding: String(valueOf("encoding") || "utf-8"),
      byteLimit:
        Number.isFinite(byteNum) && byteNum >= 1 && byteNum <= 4096
          ? byteNum
          : d.byteLimit,
    };
  }

  function openModal(mode, serverId, opts) {
    const options = opts && typeof opts === "object" ? opts : {};
    if (active) close(false);
    const profile = mode === "edit" ? lookupProfile(serverId) : null;
    const draft = createDraft(profile, serverId);
    const state = buildModal(draft, options);
    activateModal(state);
  }

  if (typeof document !== "undefined" && typeof document.addEventListener === "function") {
    document.addEventListener("zirc:locale-changed", function () {
      if (!active) return;
      const old = active.state;
      const draft = snapshotDraft(old);
      const options = { trigger: old.previousFocus };
      const next = buildModal(draft, options);
      if (draft.serverPassword && next.controls.serverPassword) {
        next.controls.serverPassword.input.value = draft.serverPassword;
      }
      if (draft.saslPassword && next.controls.saslPassword) {
        next.controls.saslPassword.input.value = draft.saslPassword;
      }
      close(false);
      activateModal(next);
    });
  }

  function openAdd(opts) {
    openModal("add", null, opts);
  }

  function openEdit(serverId, opts) {
    openModal("edit", serverId, opts);
  }

  function isOpen() {
    return Boolean(active);
  }

  function validateNickPublic(value, label) {
    return validateNick(value, label || t("network.field.nick_label"));
  }

  window.zircNetworkModal = Object.freeze({
    openAdd: openAdd,
    openEdit: openEdit,
    close: close,
    isOpen: isOpen,
    validation: Object.freeze({
      validateNick: validateNickPublic,
      validateHost: validateHost,
      validatePort: validatePort,
      validateSecret: validateSecret,
    }),
  });
})();
