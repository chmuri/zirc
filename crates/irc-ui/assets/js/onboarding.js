/**
 * First-run 3-step onboarding wizard and human-friendly notice cards for zirc.
 * Uses only safe DOM APIs (no HTML string injection).
 */
(function () {
  "use strict";

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }

  const PRESETS = Object.freeze([
    Object.freeze({
      id: "libera",
      name: "Libera.Chat",
      label: t("onboarding.preset.libera"),
      host: "irc.libera.chat",
      port: 6697,
      tls: true,
    }),
    Object.freeze({
      id: "oftc",
      name: "OFTC",
      label: t("onboarding.preset.oftc"),
      host: "irc.oftc.net",
      port: 6697,
      tls: true,
    }),
    Object.freeze({
      id: "ircnet",
      name: "IRCNet",
      label: t("onboarding.preset.ircnet"),
      host: "irc.ircnet.net",
      port: 6667,
      tls: false,
    }),
    Object.freeze({
      id: "efnet",
      name: "EFnet",
      label: t("onboarding.preset.efnet"),
      host: "irc.efnet.org",
      port: 6667,
      tls: false,
    }),
    Object.freeze({
      id: "rizon",
      name: "Rizon",
      label: t("onboarding.preset.rizon"),
      host: "irc.rizon.net",
      port: 6697,
      tls: true,
    }),
    Object.freeze({
      id: "undernet",
      name: "Undernet",
      label: t("onboarding.preset.undernet"),
      host: "irc.undernet.org",
      port: 6667,
      tls: false,
    }),
  ]);

  const DEFAULT_NICK = "zirc-user";
  const DEFAULT_PORT = 6697;
  const NICK_MAX_LEN = 30;
  const HOST_MAX_LEN = 255;
  const SHORTCUTS_TTL_MS = 12000;
  const ONBOARDING_TITLE_ID = "zirc-onboarding-title";

  // Mirrors irc-format::nick_color palettes (16 WCAG-checked colors per theme)
  // for the offline avatar preview. The foreground is picked with the same
  // WCAG 2.2 contrast formula so initials stay readable on every background.
  const AVATAR_PALETTES = Object.freeze({
    dark: Object.freeze([
      [0x7a, 0xa8, 0xff], [0x4a, 0xde, 0x96], [0xff, 0x76, 0x85], [0xf5, 0xa6, 0x5b],
      [0xcf, 0x8b, 0xff], [0x4f, 0xd1, 0xc5], [0xee, 0xd1, 0x6b], [0xff, 0x8d, 0xc7],
      [0x89, 0xc2, 0xff], [0x7b, 0xe8, 0x9a], [0xe0, 0x91, 0x72], [0x7c, 0xe3, 0xf5],
      [0xb8, 0xa1, 0xff], [0xf2, 0x8b, 0x82], [0x6d, 0xe0, 0xb8], [0xe6, 0xc1, 0x7a],
    ]),
    light: Object.freeze([
      [0x1d, 0x4e, 0xd8], [0x15, 0x7a, 0x49], [0xb9, 0x1c, 0x3a], [0x9a, 0x45, 0x05],
      [0x7e, 0x22, 0xce], [0x0d, 0x66, 0x5f], [0x7a, 0x55, 0x00], [0xad, 0x14, 0x52],
      [0x1a, 0x56, 0xc4], [0x16, 0x6f, 0x31], [0x8f, 0x3d, 0x1e], [0x0c, 0x63, 0x7a],
      [0x5b, 0x21, 0xb6], [0xa6, 0x26, 0x26], [0x0f, 0x6b, 0x4e], [0x6d, 0x4c, 0x0b],
    ]),
  });
  const AVATAR_DARK_FG = [0x0b, 0x10, 0x18];
  const AVATAR_LIGHT_FG = [0xff, 0xff, 0xff];

  let currentInstance = null;
  let shortcutsHint = null;
  let shortcutsTimer = null;
  let shortcutsShown = false;

  // -------------------------------------------------------------------------
  // DOM helpers
  // -------------------------------------------------------------------------

  function el(tag, className, attrs) {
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

  function clearNode(node) {
    if (!node) return;
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  function findById(root, id) {
    if (!root || !id) return null;
    if (root.id === id) return root;
    const children = root.children || [];
    for (let i = 0; i < children.length; i += 1) {
      const found = findById(children[i], id);
      if (found) return found;
    }
    return null;
  }

  function isHiddenNode(node, stopAt) {
    let current = node;
    while (current) {
      if (current.hidden === true) return true;
      if (current.getAttribute && current.getAttribute("aria-hidden") === "true") return true;
      if (current === stopAt) break;
      current = current.parentNode;
    }
    return false;
  }

  function isFocusableCandidate(node) {
    if (!node) return false;
    if (node.disabled === true) return false;
    if (node.type === "hidden") return false;
    const tag = String(node.tagName || "").toUpperCase();
    if (tag === "BUTTON" || tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") {
      return true;
    }
    if (tag === "A" && node.getAttribute && node.getAttribute("href")) return true;
    if (typeof node.getAttribute === "function") {
      const tabindex = node.getAttribute("tabindex");
      if (tabindex !== null && tabindex !== undefined && String(tabindex) !== "-1") {
        return true;
      }
    }
    return false;
  }

  function focusableIn(root) {
    const out = [];
    if (!root) return out;
    const walk = function (node) {
      const children = node.children || [];
      for (let i = 0; i < children.length; i += 1) {
        const child = children[i];
        if (!child) continue;
        if (child.hidden === true) continue;
        if (child.getAttribute && child.getAttribute("aria-hidden") === "true") continue;
        if (isFocusableCandidate(child) && !isHiddenNode(child, root)) {
          out.push(child);
        }
        walk(child);
      }
    };
    walk(root);
    return out;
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
  // Deterministic avatar fallback (mirrors irc-format::generate_avatar_svg)
  // -------------------------------------------------------------------------

  function utf8Bytes(text) {
    const out = [];
    const str = String(text || "");
    for (let i = 0; i < str.length; i += 1) {
      let code = str.charCodeAt(i);
      if (code >= 0xd800 && code <= 0xdbff && i + 1 < str.length) {
        const next = str.charCodeAt(i + 1);
        if (next >= 0xdc00 && next <= 0xdfff) {
          code = ((code - 0xd800) << 10) + (next - 0xdc00) + 0x10000;
          i += 1;
        }
      }
      if (code < 0x80) {
        out.push(code);
      } else if (code < 0x800) {
        out.push(0xc0 | (code >> 6), 0x80 | (code & 0x3f));
      } else if (code < 0x10000) {
        out.push(0xe0 | (code >> 12), 0x80 | ((code >> 6) & 0x3f), 0x80 | (code & 0x3f));
      } else {
        out.push(
          0xf0 | (code >> 18),
          0x80 | ((code >> 12) & 0x3f),
          0x80 | ((code >> 6) & 0x3f),
          0x80 | (code & 0x3f)
        );
      }
    }
    return out;
  }

  function normalizeAvatarNick(nick) {
    const raw = String(nick || "");
    const pipe = raw.indexOf("|");
    const base = pipe >= 0 ? raw.slice(0, pipe) : raw;
    let end = base.length;
    while (end > 0 && base.charAt(end - 1) === "_") end -= 1;
    const chosen = end > 0 ? base.slice(0, end) : base;
    let out = "";
    for (let i = 0; i < chosen.length; i += 1) {
      const ch = chosen.charAt(i);
      const code = chosen.charCodeAt(i);
      if (code >= 65 && code <= 90) out += String.fromCharCode(code + 32);
      else out += ch;
    }
    return out;
  }

  function hashNickFnv1a(nick) {
    const offset = BigInt("0xcbf29ce484222325");
    const prime = BigInt("0x100000001b3");
    const mask = BigInt("0xffffffffffffffff");
    let hash = offset;
    const bytes = utf8Bytes(normalizeAvatarNick(nick));
    for (let i = 0; i < bytes.length; i += 1) {
      hash ^= BigInt(bytes[i]);
      hash = (hash * prime) & mask;
    }
    return hash;
  }

  function isAvatarAlnum(ch) {
    if (/[A-Za-z0-9]/.test(ch)) return true;
    const code = ch.charCodeAt(0);
    if (code < 128) return false;
    return ch.toLowerCase() !== ch.toUpperCase() || /[0-9]/.test(ch);
  }

  function avatarInitials(nick) {
    const raw = String(nick || "");
    const pipe = raw.indexOf("|");
    const base = pipe >= 0 ? raw.slice(0, pipe) : raw;
    const chars = Array.from(base);
    let out = "";
    for (let i = 0; i < chars.length && out.length < 2; i += 1) {
      const ch = chars[i];
      if (!isAvatarAlnum(ch)) continue;
      const upper = ch.toUpperCase();
      out += upper.charAt(0);
    }
    return out.length > 0 ? out : "?";
  }

  function relativeLuminance(rgb) {
    function linearize(channel) {
      const srgb = channel / 255;
      if (srgb <= 0.04045) return srgb / 12.92;
      return Math.pow((srgb + 0.055) / 1.055, 2.4);
    }
    return 0.2126 * linearize(rgb[0]) + 0.7152 * linearize(rgb[1]) + 0.0722 * linearize(rgb[2]);
  }

  function contrastRatio(a, b) {
    const la = relativeLuminance(a);
    const lb = relativeLuminance(b);
    const lighter = la >= lb ? la : lb;
    const darker = la >= lb ? lb : la;
    return (lighter + 0.05) / (darker + 0.05);
  }

  function toHex(rgb) {
    let out = "#";
    for (let i = 0; i < 3; i += 1) {
      const part = Math.max(0, Math.min(255, rgb[i])).toString(16).toUpperCase();
      out += part.length < 2 ? "0" + part : part;
    }
    return out;
  }

  function avatarForNick(nick) {
    const raw = String(nick || "").trim() || DEFAULT_NICK;
    const theme =
      document.documentElement && typeof document.documentElement.getAttribute === "function"
        ? document.documentElement.getAttribute("data-theme") || "dark"
        : "dark";
    const palette =
      theme === "light" || theme === "high-contrast" ? AVATAR_PALETTES.light : AVATAR_PALETTES.dark;
    const idx = Number(hashNickFnv1a(raw) % BigInt(16));
    const bg = palette[idx] || palette[0];
    const darkContrast = contrastRatio(AVATAR_DARK_FG, bg);
    const lightContrast = contrastRatio(AVATAR_LIGHT_FG, bg);
    const fg = darkContrast >= lightContrast ? AVATAR_DARK_FG : AVATAR_LIGHT_FG;
    return {
      nick: raw,
      initials: avatarInitials(raw),
      bg: toHex(bg),
      fg: toHex(fg),
    };
  }

  // -------------------------------------------------------------------------
  // Validation (shared with the network modal when loaded)
  // -------------------------------------------------------------------------

  function sharedValidation() {
    const api = window.zircNetworkModal;
    if (api && api.validation && typeof api.validation === "object") {
      return api.validation;
    }
    return null;
  }

  function validateNickValue(value, label) {
    const shared = sharedValidation();
    if (shared && typeof shared.validateNick === "function") {
      return shared.validateNick(value, label);
    }
    const v = String(value || "").trim();
    const fieldLabel = label || t("network.field.nick_label");
    if (v.length === 0) return t("network.validation.nick_required", { label: fieldLabel });
    if (v.length > NICK_MAX_LEN) return t("network.validation.nick_too_long", { max: NICK_MAX_LEN });
    if (/[\s\u0000-\u001F\u007F]/.test(v)) return t("network.validation.nick_invalid");
    if (/^[*?!@#&:]/.test(v)) return t("network.validation.nick_bad_start");
    if (!/^[A-Za-z\[\]\\`_^{|}-][A-Za-z0-9\-\[\]\\`_^{|}]*$/.test(v)) {
      return t("network.validation.nick_bad_chars");
    }
    return "";
  }

  function validateHostValue(value) {
    const shared = sharedValidation();
    if (shared && typeof shared.validateHost === "function") {
      return shared.validateHost(value);
    }
    const v = String(value || "").trim();
    if (v.length === 0) return t("network.validation.host_required");
    if (v.length > HOST_MAX_LEN) return t("network.validation.host_too_long");
    if (/[\s\u0000-\u001F\u007F]/.test(v)) return t("network.validation.host_invalid");
    return "";
  }

  function validatePortValue(value) {
    const shared = sharedValidation();
    if (shared && typeof shared.validatePort === "function") {
      return shared.validatePort(value);
    }
    const v = String(value || "").trim();
    if (!/^\d+$/.test(v)) return t("network.validation.port_range");
    const parsed = Number.parseInt(v, 10);
    if (!Number.isFinite(parsed) || parsed < 1 || parsed > 65535) {
      return t("network.validation.port_range");
    }
    return "";
  }

  // -------------------------------------------------------------------------
  // Onboarding state & helpers
  // -------------------------------------------------------------------------

  function newState() {
    return {
      step: 1,
      nick: "",
      presetId: PRESETS[0].id,
      custom: { host: "", port: String(DEFAULT_PORT), tls: true },
      touched: { nick: false, host: false, port: false },
      submitted: false,
      submitting: false,
      connectionError: "",
      connectionErrorTitle: "",
    };
  }

  function presetById(id) {
    for (let i = 0; i < PRESETS.length; i += 1) {
      if (PRESETS[i].id === id) return PRESETS[i];
    }
    return null;
  }

  function effectiveConfig(state) {
    const preset = presetById(state.presetId);
    if (preset) {
      return {
        presetId: preset.id,
        name: preset.name,
        host: preset.host,
        port: preset.port,
        tls: Boolean(preset.tls),
      };
    }
    const host = String(state.custom.host || "").trim();
    const parsedPort = Number.parseInt(String(state.custom.port || "").trim(), 10);
    const port =
      Number.isFinite(parsedPort) && parsedPort >= 1 && parsedPort <= 65535
        ? parsedPort
        : DEFAULT_PORT;
    return {
      presetId: "custom",
      name: host || t("onboarding.summary_custom"),
      host: host,
      port: port,
      tls: Boolean(state.custom.tls),
    };
  }

  function effectiveNick(state) {
    return String(state.nick || "").trim() || DEFAULT_NICK;
  }

  function computeErrors(state) {
    const errors = {};
    const nick = String(state.nick || "").trim();
    if (nick.length > 0) {
      const msg = validateNickValue(nick, t("network.field.nick_label"));
      if (msg) errors.nick = msg;
    }
    if (state.presetId === "custom") {
      const hostMsg = validateHostValue(state.custom.host);
      if (hostMsg) errors.host = hostMsg;
      const portMsg = validatePortValue(state.custom.port);
      if (portMsg) errors.port = portMsg;
    }
    return errors;
  }

  function errorsForStep(state, step) {
    const all = computeErrors(state);
    const out = {};
    if (step >= 1 && all.nick) out.nick = all.nick;
    if (step >= 2 && state.presetId === "custom") {
      if (all.host) out.host = all.host;
      if (all.port) out.port = all.port;
    }
    return out;
  }

  function paintField(input, errorEl, message, describedByBase) {
    if (!input || !errorEl) return;
    const invalid = Boolean(message);
    if (invalid) {
      input.classList.add("is-invalid");
      input.setAttribute("aria-invalid", "true");
      errorEl.textContent = message;
      errorEl.hidden = false;
      if (describedByBase) {
        input.setAttribute("aria-describedby", describedByBase + " " + errorEl.id);
      } else {
        input.setAttribute("aria-describedby", errorEl.id);
      }
    } else {
      input.classList.remove("is-invalid");
      input.removeAttribute("aria-invalid");
      errorEl.textContent = "";
      errorEl.hidden = true;
      if (describedByBase) input.setAttribute("aria-describedby", describedByBase);
      else input.removeAttribute("aria-describedby");
    }
  }

  function updateAvatarPreview(inst) {
    const refs = inst.refs || {};
    if (!refs.avatar) return;
    const avatar = avatarForNick(effectiveNick(inst.state));
    refs.avatar.textContent = avatar.initials;
    if (refs.avatar.style && typeof refs.avatar.style === "object") {
      refs.avatar.style.backgroundColor = avatar.bg;
      refs.avatar.style.color = avatar.fg;
    }
    refs.avatar.setAttribute("aria-label", t("onboarding.avatar_aria", { nick: avatar.nick }));
    if (refs.avatarNick) refs.avatarNick.textContent = avatar.nick;
  }

  function updateValidationUI(inst) {
    const refs = inst.refs || {};
    const state = inst.state;
    const errors = computeErrors(state);
    const showNick = state.touched.nick || state.submitted;
    const showHost = state.touched.host || state.submitted;
    const showPort = state.touched.port || state.submitted;
    const nickMsg = showNick ? errors.nick || "" : "";
    const hostMsg = state.presetId === "custom" && showHost ? errors.host || "" : "";
    const portMsg = state.presetId === "custom" && showPort ? errors.port || "" : "";
    if (refs.nickInput) {
      paintField(refs.nickInput, refs.nickError, nickMsg, "onboarding-nick-hint");
    }
    if (refs.hostInput) paintField(refs.hostInput, refs.hostError, hostMsg, "");
    if (refs.portInput) paintField(refs.portInput, refs.portError, portMsg, "onboarding-port-hint");
    const stepErrors = errorsForStep(state, state.step);
    const invalid =
      state.step === 1
        ? Boolean(stepErrors.nick)
        : state.step === 2
          ? Boolean(stepErrors.host || stepErrors.port)
          : Boolean(errors.nick || (state.presetId === "custom" && (errors.host || errors.port)));
    if (refs.nextButton) refs.nextButton.disabled = invalid || state.submitting;
    if (refs.backButton) refs.backButton.disabled = state.submitting;
    if (refs.startButton) refs.startButton.disabled = invalid || state.submitting;
  }

  // -------------------------------------------------------------------------
  // Step rendering
  // -------------------------------------------------------------------------

  function renderProgress(state) {
    const wrap = el("div", "zirc-onboarding-progress", {
      role: "group",
      "aria-label": t("onboarding.aria"),
    });
    const labels = [
      t("onboarding.progress_nick"),
      t("onboarding.progress_network"),
      t("onboarding.progress_ready"),
    ];
    for (let i = 0; i < 3; i += 1) {
      const stepNumber = i + 1;
      const item = el("div", "zirc-onboarding-progress-step");
      const dot = el("span", "zirc-onboarding-progress-dot");
      dot.textContent = String(stepNumber);
      const label = el("span", "zirc-onboarding-progress-label");
      label.textContent = labels[i];
      item.appendChild(dot);
      item.appendChild(label);
      if (stepNumber < state.step) item.classList.add("is-done");
      if (stepNumber === state.step) {
        item.classList.add("is-active");
        item.setAttribute("aria-current", "step");
      }
      wrap.appendChild(item);
    }
    return wrap;
  }

  function renderStepNick(inst, state, card) {
    const refs = inst.refs;
    const wrap = el("div", "zirc-onboarding-step");
    const grid = el("div", "zirc-onboarding-nick-row");

    const field = el("div", "zirc-field");
    const label = el("label", "zirc-field-label", { for: "onboarding-nick-input" });
    label.textContent = t("onboarding.nick_label");
    field.appendChild(label);

    const input = el("input", "zirc-input zirc-onboarding-nick-input", {
      id: "onboarding-nick-input",
      type: "text",
      maxlength: String(NICK_MAX_LEN),
      autocomplete: "off",
      spellcheck: "false",
      placeholder: t("onboarding.nick_placeholder"),
      "aria-describedby": "onboarding-nick-hint onboarding-nick-error",
    });
    input.value = state.nick;
    field.appendChild(input);

    const hint = el("p", "zirc-field-hint", { id: "onboarding-nick-hint" });
    hint.textContent = t("onboarding.nick_hint");
    field.appendChild(hint);

    const errorEl = el("p", "zirc-field-error", {
      id: "onboarding-nick-error",
      role: "alert",
    });
    errorEl.hidden = true;
    field.appendChild(errorEl);

    input.addEventListener("input", function () {
      state.nick = input.value;
      state.touched.nick = true;
      updateAvatarPreview(inst);
      updateValidationUI(inst);
    });
    input.addEventListener("blur", function () {
      state.touched.nick = true;
      updateValidationUI(inst);
    });
    input.addEventListener("keydown", function (event) {
      if (event && event.key === "Enter") {
        event.preventDefault();
        goNext(inst);
      }
    });

    refs.nickInput = input;
    refs.nickError = errorEl;
    refs.nickHint = hint;

    grid.appendChild(field);

    const preview = el("div", "zirc-onboarding-avatar-preview");
    const avatar = el("div", "zirc-onboarding-avatar", { role: "img" });
    const avatarNick = el("span", "zirc-onboarding-avatar-nick");
    preview.appendChild(avatar);
    preview.appendChild(avatarNick);
    refs.avatar = avatar;
    refs.avatarNick = avatarNick;
    grid.appendChild(preview);

    wrap.appendChild(grid);
    card.appendChild(wrap);
    updateAvatarPreview(inst);
  }

  function renderStepNetwork(inst, state, card) {
    const refs = inst.refs;
    const wrap = el("div", "zirc-onboarding-step");

    const presetsWrap = el("div", "zirc-onboarding-presets", {
      role: "group",
      "aria-label": t("onboarding.presets_aria"),
    });

    function makePresetButton(id, name, meta, active) {
      const btn = el("button", "zirc-onboarding-preset", {
        type: "button",
        id: "onboarding-preset-" + id,
        "aria-pressed": active ? "true" : "false",
        "data-preset": id,
      });
      if (active) btn.classList.add("is-active");
      const nameEl = el("span", "zirc-onboarding-preset-name");
      nameEl.textContent = name;
      const metaEl = el("span", "zirc-onboarding-preset-meta");
      metaEl.textContent = meta;
      btn.appendChild(nameEl);
      btn.appendChild(metaEl);
      return btn;
    }

    PRESETS.forEach(function (preset) {
      const active = state.presetId === preset.id;
      const meta =
        preset.host + ":" + String(preset.port) + (preset.tls ? " \u00b7 TLS" : "");
      const btn = makePresetButton(preset.id, preset.name, meta, active);
      btn.addEventListener("click", function () {
        state.presetId = preset.id;
        state.submitted = false;
        state.connectionError = "";
        state.connectionErrorTitle = "";
        render(inst, { focusId: "onboarding-preset-" + preset.id });
      });
      presetsWrap.appendChild(btn);
    });

    const customActive = state.presetId === "custom";
    const customBtn = makePresetButton(
      "custom",
      t("onboarding.preset_custom"),
      t("onboarding.custom_meta"),
      customActive
    );
    customBtn.classList.add("is-custom");
    customBtn.addEventListener("click", function () {
      state.presetId = "custom";
      state.submitted = false;
      state.connectionError = "";
      state.connectionErrorTitle = "";
      render(inst, { focusId: "onboarding-host-input" });
    });
    presetsWrap.appendChild(customBtn);
    wrap.appendChild(presetsWrap);

    const customBlock = el("div", "zirc-onboarding-custom");
    customBlock.hidden = state.presetId !== "custom";

    const hostField = el("div", "zirc-field");
    const hostLabel = el("label", "zirc-field-label", { for: "onboarding-host-input" });
    hostLabel.textContent = t("onboarding.custom_host_label");
    hostField.appendChild(hostLabel);
    const hostInput = el("input", "zirc-input zirc-onboarding-host-input", {
      id: "onboarding-host-input",
      type: "text",
      maxlength: String(HOST_MAX_LEN),
      autocomplete: "off",
      spellcheck: "false",
      placeholder: t("onboarding.custom_host"),
      "aria-describedby": "onboarding-host-error",
    });
    hostInput.value = state.custom.host;
    hostField.appendChild(hostInput);
    const hostError = el("p", "zirc-field-error", {
      id: "onboarding-host-error",
      role: "alert",
    });
    hostError.hidden = true;
    hostField.appendChild(hostError);
    hostInput.addEventListener("input", function () {
      state.custom.host = hostInput.value;
      state.touched.host = true;
      updateValidationUI(inst);
    });
    hostInput.addEventListener("blur", function () {
      state.touched.host = true;
      updateValidationUI(inst);
    });
    hostInput.addEventListener("keydown", function (event) {
      if (event && event.key === "Enter") {
        event.preventDefault();
        goNext(inst);
      }
    });
    refs.hostInput = hostInput;
    refs.hostError = hostError;
    customBlock.appendChild(hostField);

    const portField = el("div", "zirc-field");
    const portLabel = el("label", "zirc-field-label", { for: "onboarding-port-input" });
    portLabel.textContent = t("onboarding.custom_port_label");
    portField.appendChild(portLabel);
    const portInput = el("input", "zirc-input zirc-onboarding-port-input", {
      id: "onboarding-port-input",
      type: "number",
      min: "1",
      max: "65535",
      inputmode: "numeric",
      autocomplete: "off",
      "aria-describedby": "onboarding-port-hint onboarding-port-error",
    });
    portInput.value = state.custom.port;
    portField.appendChild(portInput);
    const portHint = el("p", "zirc-field-hint", { id: "onboarding-port-hint" });
    portHint.textContent = t("onboarding.custom_port_hint");
    portField.appendChild(portHint);
    const portError = el("p", "zirc-field-error", {
      id: "onboarding-port-error",
      role: "alert",
    });
    portError.hidden = true;
    portField.appendChild(portError);
    portInput.addEventListener("input", function () {
      state.custom.port = portInput.value;
      state.touched.port = true;
      updateValidationUI(inst);
    });
    portInput.addEventListener("blur", function () {
      state.touched.port = true;
      updateValidationUI(inst);
    });
    portInput.addEventListener("keydown", function (event) {
      if (event && event.key === "Enter") {
        event.preventDefault();
        goNext(inst);
      }
    });
    refs.portInput = portInput;
    refs.portError = portError;
    refs.portHint = portHint;
    customBlock.appendChild(portField);

    const tlsField = el("div", "zirc-field zirc-onboarding-tls");
    const tlsRow = el("label", "zirc-checkbox-row");
    const tlsInput = el("input", "zirc-checkbox", {
      id: "onboarding-tls-input",
      type: "checkbox",
    });
    tlsInput.checked = Boolean(state.custom.tls);
    const tlsText = el("span", "zirc-checkbox-label");
    tlsText.textContent = t("onboarding.tls_label");
    tlsRow.appendChild(tlsInput);
    tlsRow.appendChild(tlsText);
    tlsField.appendChild(tlsRow);
    tlsInput.addEventListener("change", function () {
      state.custom.tls = Boolean(tlsInput.checked);
    });
    refs.tlsInput = tlsInput;
    customBlock.appendChild(tlsField);

    wrap.appendChild(customBlock);
    card.appendChild(wrap);
  }

  function renderSummaryRow(labelText, value) {
    const row = el("li", "zirc-onboarding-summary-row");
    const label = el("span", "zirc-onboarding-summary-label");
    label.textContent = labelText;
    const val = el("span", "zirc-onboarding-summary-value");
    val.textContent = value;
    row.appendChild(label);
    row.appendChild(val);
    return row;
  }

  function renderStepReady(inst, state, card) {
    const refs = inst.refs;
    const config = effectiveConfig(state);
    const wrap = el("div", "zirc-onboarding-step");

    const summary = el("ul", "zirc-onboarding-summary");
    summary.setAttribute(
      "aria-label",
      t("onboarding.summary", {
        nick: effectiveNick(state),
        host: config.host,
        port: config.port,
        tls: config.tls ? t("onboarding.tls_suffix") : "",
      })
    );
    summary.appendChild(renderSummaryRow(t("onboarding.summary_nick"), effectiveNick(state)));
    summary.appendChild(
      renderSummaryRow(
        t("onboarding.summary_network"),
        config.presetId === "custom" ? t("onboarding.summary_custom") : config.name
      )
    );
    summary.appendChild(
      renderSummaryRow(t("onboarding.summary_server"), config.host + ":" + String(config.port))
    );
    summary.appendChild(
      renderSummaryRow(
        t("onboarding.summary_tls"),
        config.tls ? t("onboarding.tls_on") : t("onboarding.tls_off")
      )
    );
    wrap.appendChild(summary);

    if (state.connectionError) {
      const errorBox = el("div", "zirc-onboarding-error", { role: "alert" });
      const title = el("strong", "zirc-onboarding-error-title");
      title.textContent = state.connectionErrorTitle || t("onboarding.connection_error_title");
      const body = el("p", "zirc-onboarding-error-body");
      body.textContent = state.connectionError;
      errorBox.appendChild(title);
      errorBox.appendChild(body);
      wrap.appendChild(errorBox);
    }

    const status = el("p", "zirc-onboarding-status", { role: "status" });
    status.textContent = t("onboarding.connecting", {
      host: config.host,
      port: config.port,
    });
    status.hidden = !state.submitting || Boolean(state.connectionError);
    wrap.appendChild(status);
    refs.statusEl = status;

    card.appendChild(wrap);
  }

  function renderFooter(inst, state, card) {
    const refs = inst.refs;
    const footer = el("div", "zirc-onboarding-footer");

    const skipBtn = el("button", "zirc-btn-secondary zirc-onboarding-skip", {
      type: "button",
      id: "onboarding-skip",
    });
    skipBtn.textContent = t("onboarding.skip");
    skipBtn.addEventListener("click", function () {
      handleSkip(inst);
    });
    footer.appendChild(skipBtn);

    const nav = el("div", "zirc-onboarding-nav");
    if (state.step > 1) {
      const backBtn = el("button", "zirc-btn-secondary zirc-onboarding-back", {
        type: "button",
        id: "onboarding-back",
      });
      backBtn.textContent = t("onboarding.back");
      backBtn.disabled = state.submitting;
      backBtn.addEventListener("click", function () {
        if (inst.state.submitting) return;
        inst.state.step -= 1;
        inst.state.submitted = false;
        render(inst, { focusFirst: true });
      });
      refs.backButton = backBtn;
      nav.appendChild(backBtn);
    }

    if (state.step < 3) {
      const nextBtn = el("button", "zirc-btn-primary zirc-onboarding-next", {
        type: "button",
        id: "onboarding-next",
      });
      nextBtn.textContent = t("onboarding.next");
      nextBtn.disabled = state.submitting;
      nextBtn.addEventListener("click", function () {
        goNext(inst);
      });
      refs.nextButton = nextBtn;
      nav.appendChild(nextBtn);
    } else {
      const startBtn = el("button", "zirc-btn-primary zirc-onboarding-start", {
        type: "button",
        id: "onboarding-start",
      });
      startBtn.textContent = t("onboarding.launch");
      startBtn.disabled = state.submitting;
      startBtn.addEventListener("click", function () {
        handleStart(inst);
      });
      refs.startButton = startBtn;
      nav.appendChild(startBtn);
    }

    footer.appendChild(nav);
    card.appendChild(footer);
  }

  function stepTitle(step) {
    if (step === 1) return t("onboarding.step_nick_title");
    if (step === 2) return t("onboarding.step_network_title");
    return t("onboarding.step_ready_title");
  }

  function render(inst, opts) {
    if (!inst || !inst.container) return;
    const options = opts && typeof opts === "object" ? opts : {};
    const active = document.activeElement;
    const previousFocusId =
      active && active.id && active !== document.body ? active.id : "";
    const state = inst.state;

    clearNode(inst.container);
    inst.refs = {};

    const card = el("section", "zirc-onboarding-card", {
      tabindex: "-1",
    });
    inst.refs.card = card;
    inst.refs.container = inst.container;

    const header = el("div", "zirc-onboarding-header");
    const titleGroup = el("div", "zirc-onboarding-title-group");
    const heading = el("h2", "zirc-onboarding-title", { id: ONBOARDING_TITLE_ID });
    heading.textContent = stepTitle(state.step);
    titleGroup.appendChild(heading);
    const stepCount = el("p", "zirc-onboarding-step-count");
    stepCount.textContent = t("onboarding.step", { step: state.step });
    titleGroup.appendChild(stepCount);
    header.appendChild(titleGroup);
    card.appendChild(header);

    card.appendChild(renderProgress(state));

    if (state.step === 1) renderStepNick(inst, state, card);
    else if (state.step === 2) renderStepNetwork(inst, state, card);
    else renderStepReady(inst, state, card);

    renderFooter(inst, state, card);
    inst.container.appendChild(card);

    updateValidationUI(inst);

    let target = null;
    if (options.focusId) target = findById(card, options.focusId);
    if (!target && options.preserveFocus && previousFocusId) {
      target = findById(card, previousFocusId);
    }
    if (!target && options.focusFirst) {
      if (state.step === 1) target = inst.refs.nickInput || null;
      else if (state.step === 2) target = findById(card, "onboarding-preset-" + state.presetId);
      else target = inst.refs.startButton || null;
    }
    if (target) {
      safeFocus(target);
    } else if (options.focusFirst && !focusableIn(card).length) {
      safeFocus(card);
    }
  }

  // -------------------------------------------------------------------------
  // Navigation & callbacks
  // -------------------------------------------------------------------------

  function firstInvalidId(state) {
    const errors = computeErrors(state);
    if (state.step === 1) return errors.nick ? "onboarding-nick-input" : "";
    if (state.step === 2) {
      if (state.presetId !== "custom") return "";
      if (errors.host) return "onboarding-host-input";
      if (errors.port) return "onboarding-port-input";
    }
    return "";
  }

  function goNext(inst) {
    const state = inst.state;
    if (state.submitting) return;
    if (state.step === 1) {
      if (String(state.nick || "").trim().length === 0) state.nick = DEFAULT_NICK;
      state.touched.nick = true;
    } else if (state.step === 2) {
      if (state.presetId === "custom") {
        state.touched.host = true;
        state.touched.port = true;
      }
    }
    state.submitted = true;
    const errors = errorsForStep(state, state.step);
    if (Object.keys(errors).length > 0) {
      const invalidId = firstInvalidId(state);
      render(inst, { focusId: invalidId || undefined, preserveFocus: true });
      return;
    }
    state.submitted = false;
    state.step += 1;
    state.connectionError = "";
    state.connectionErrorTitle = "";
    render(inst, { focusFirst: true });
  }

  function handleStart(inst) {
    const state = inst.state;
    if (state.submitting) return;
    state.submitted = true;
    state.touched.nick = true;
    state.touched.host = true;
    state.touched.port = true;
    const errors = computeErrors(state);
    if (Object.keys(errors).length > 0) {
      if (errors.nick) {
        state.step = 1;
        state.submitted = true;
        render(inst, { focusFirst: true });
      } else {
        state.step = 2;
        state.submitted = true;
        render(inst, { focusFirst: true });
      }
      return;
    }
    state.submitted = false;
    state.submitting = true;
    state.connectionError = "";
    state.connectionErrorTitle = "";
    const config = effectiveConfig(state);
    const result = {
      nick: effectiveNick(state),
      presetId: config.presetId,
      name: config.presetId === "custom" ? config.host : config.name,
      host: config.host,
      port: config.port,
      tls: config.tls,
    };
    render(inst, { focusId: "onboarding-start", preserveFocus: true });
    if (typeof inst.onComplete === "function") {
      try {
        inst.onComplete(result);
      } catch (_err) {
        state.submitting = false;
        render(inst, { preserveFocus: true });
      }
    }
  }

  function handleSkip(inst) {
    if (!inst) return;
    const options = inst.options || {};
    if (typeof options.onSkip === "function") {
      options.onSkip();
      return;
    }
    if (typeof inst.onComplete === "function") {
      inst.onComplete({ skipped: true });
    }
  }

  // -------------------------------------------------------------------------
  // Focus trap & listener cleanup
  // -------------------------------------------------------------------------

  function isActiveInstance(inst) {
    return currentInstance === inst && inst.container && !inst.container.hidden;
  }

  function keydownHandler(inst) {
    return function (event) {
      if (!isActiveInstance(inst)) return;
      const key = event && event.key;
      if (key === "Escape" || key === "Esc") {
        // First-run decision: Esc never dismisses onboarding; only "Skip".
        if (typeof event.preventDefault === "function") event.preventDefault();
        if (typeof event.stopPropagation === "function") event.stopPropagation();
        return;
      }
      if (key !== "Tab") return;
      const card = inst.refs && inst.refs.card;
      if (!card) return;
      const items = focusableIn(card);
      if (items.length === 0) {
        if (typeof event.preventDefault === "function") event.preventDefault();
        safeFocus(card);
        return;
      }
      const active = document.activeElement;
      const index = items.indexOf(active);
      let nextIndex;
      if (event.shiftKey) {
        nextIndex = index <= 0 ? items.length - 1 : index - 1;
      } else {
        nextIndex = index < 0 || index >= items.length - 1 ? 0 : index + 1;
      }
      if (typeof event.preventDefault === "function") event.preventDefault();
      safeFocus(items[nextIndex]);
    };
  }

  function focusInHandler(inst) {
    return function (event) {
      if (!isActiveInstance(inst)) return;
      const card = inst.refs && inst.refs.card;
      if (!card) return;
      const target = event && event.target;
      if (target && (target === card || card.contains(target))) return;
      const items = focusableIn(card);
      if (items.length > 0) safeFocus(items[0]);
      else safeFocus(card);
    };
  }

  function detachInstance(inst) {
    if (!inst) return;
    try {
      if (inst.keydownHandler) {
        document.removeEventListener("keydown", inst.keydownHandler, true);
      }
      if (inst.focusInHandler) {
        document.removeEventListener("focusin", inst.focusInHandler, true);
      }
      if (inst.localeHandler) {
        document.removeEventListener("zirc:locale-changed", inst.localeHandler);
      }
    } catch (_err) {
      // Listener removal is best-effort in restricted DOM environments.
    }
  }

  /**
   * Mounts the 3-step onboarding wizard into `container`.
   * Step 1: Nickname with RFC validation and deterministic avatar preview
   * Step 2: Preset (Libera.Chat / OFTC / ...) or custom server
   * Step 3: Ready summary + Launch
   */
  function mountOnboarding(container, onComplete, options) {
    if (!container) return;
    if (currentInstance) {
      detachInstance(currentInstance);
      currentInstance = null;
    }
    const inst = {
      container: container,
      onComplete: typeof onComplete === "function" ? onComplete : null,
      options: options && typeof options === "object" ? options : {},
      state: newState(),
      refs: {},
      keydownHandler: null,
      focusInHandler: null,
      localeHandler: null,
    };
    inst.keydownHandler = keydownHandler(inst);
    inst.focusInHandler = focusInHandler(inst);
    inst.localeHandler = function () {
      if (!isActiveInstance(inst)) return;
      render(inst, { preserveFocus: true });
    };
    currentInstance = inst;
    inst.container.hidden = false;
    try {
      document.addEventListener("keydown", inst.keydownHandler, true);
      document.addEventListener("focusin", inst.focusInHandler, true);
      document.addEventListener("zirc:locale-changed", inst.localeHandler);
    } catch (_err) {
      // Listener registration is best-effort in minimal DOM environments.
    }
    render(inst, { focusFirst: true });
    return inst;
  }

  function unmountOnboarding() {
    if (!currentInstance) return;
    const inst = currentInstance;
    detachInstance(inst);
    currentInstance = null;
  }

  function setConnectionError(message, title) {
    if (!currentInstance) return false;
    const inst = currentInstance;
    inst.state.connectionError = String(message || "");
    inst.state.connectionErrorTitle = String(title || "");
    inst.state.submitting = false;
    render(inst, { preserveFocus: true });
    return true;
  }

  function clearConnectionError() {
    if (!currentInstance) return false;
    const inst = currentInstance;
    if (!inst.state.connectionError) return true;
    inst.state.connectionError = "";
    inst.state.connectionErrorTitle = "";
    render(inst, { preserveFocus: true });
    return true;
  }

  // -------------------------------------------------------------------------
  // Shortcuts hint after the first successful connection (session only)
  // -------------------------------------------------------------------------

  function buildShortcutsHintContent(hint) {
    clearNode(hint);
    hint.setAttribute("role", "status");
    hint.setAttribute("aria-label", t("onboarding.shortcuts_title"));
    const header = el("div", "zirc-onboarding-shortcuts-header");
    const title = el("span", "zirc-onboarding-shortcuts-title");
    title.textContent = t("onboarding.shortcuts_title");
    header.appendChild(title);
    const closeBtn = el("button", "zirc-onboarding-shortcuts-close", {
      type: "button",
      "aria-label": t("onboarding.shortcuts_close"),
      title: t("onboarding.shortcuts_close"),
    });
    closeBtn.textContent = "\u00d7";
    closeBtn.addEventListener("click", function () {
      hideShortcutsHint();
    });
    header.appendChild(closeBtn);
    hint.appendChild(header);

    const list = el("div", "zirc-onboarding-shortcuts-list");
    const entries = [
      ["Ctrl+K", t("onboarding.shortcuts_quick_switch")],
      ["Ctrl+F", t("onboarding.shortcuts_search")],
      ["/join", t("onboarding.shortcuts_join")],
    ];
    entries.forEach(function (entry) {
      const item = el("span", "zirc-onboarding-shortcuts-item");
      const kbd = el("kbd", "zirc-onboarding-shortcuts-kbd");
      kbd.textContent = entry[0];
      const label = el("span", "zirc-onboarding-shortcuts-label");
      label.textContent = entry[1];
      item.appendChild(kbd);
      item.appendChild(label);
      list.appendChild(item);
    });
    hint.appendChild(list);
  }

  function hideShortcutsHint() {
    if (shortcutsTimer !== null) {
      if (typeof window.clearTimeout === "function") window.clearTimeout(shortcutsTimer);
      else clearTimeout(shortcutsTimer);
      shortcutsTimer = null;
    }
    if (!shortcutsHint) return;
    try {
      if (shortcutsHint.__localeHandler) {
        document.removeEventListener("zirc:locale-changed", shortcutsHint.__localeHandler);
      }
    } catch (_err) {
      // Ignore cleanup failures in minimal DOM environments.
    }
    if (shortcutsHint.parentNode) shortcutsHint.parentNode.removeChild(shortcutsHint);
    shortcutsHint = null;
  }

  function showShortcutsHint(options) {
    const opts = options && typeof options === "object" ? options : {};
    if (shortcutsShown && !opts.force) return false;
    shortcutsShown = true;
    hideShortcutsHint();
    const host = document.getElementById("chat-area") || document.body;
    if (!host) return false;
    const hint = el("aside", "zirc-onboarding-shortcuts");
    shortcutsHint = hint;
    buildShortcutsHintContent(hint);
    hint.__localeHandler = function () {
      if (shortcutsHint !== hint) return;
      buildShortcutsHintContent(hint);
    };
    try {
      document.addEventListener("zirc:locale-changed", hint.__localeHandler);
    } catch (_err) {
      // Locale listener is best-effort.
    }
    host.appendChild(hint);
    const ttl = opts.autoHideMs !== undefined ? Number(opts.autoHideMs) : SHORTCUTS_TTL_MS;
    if (Number.isFinite(ttl) && ttl > 0) {
      const setTimer = typeof window.setTimeout === "function" ? window.setTimeout : setTimeout;
      shortcutsTimer = setTimer(function () {
        shortcutsTimer = null;
        hideShortcutsHint();
      }, ttl);
    }
    return true;
  }

  // -------------------------------------------------------------------------
  // Notice cards (TASK-08.04)
  // -------------------------------------------------------------------------

  function normalizeNoticeSeverity(value) {
    if (typeof value !== "string") return "info";
    const normalized = value.toLowerCase();
    if (normalized === "error") return "error";
    if (normalized === "warn" || normalized === "warning") return "warn";
    return "info";
  }

  function noticeActionLabel(action) {
    if (!action || typeof action !== "object") return t("notice.action.apply");
    if (typeof action.label === "string" && action.label.trim().length > 0) {
      return action.label.trim();
    }
    if (action.type === "use_alternate_nick") {
      const nick = typeof action.nick === "string" && action.nick.trim().length > 0
        ? action.nick.trim()
        : t("notice.action.other_nick");
      return t("notice.action.use_nick", { nick: nick });
    }
    if (action.type === "reconnect_now") return t("notice.action.reconnect_now");
    if (action.type === "edit_credentials") return t("notice.action.edit_credentials");
    if (action.type === "change_nick") return t("notice.action.change_nick");
    if (action.type === "details") return t("notice.action.details");
    return t("notice.action.apply");
  }

  function noticeActionsOf(notice) {
    if (notice && Array.isArray(notice.actions)) {
      return notice.actions.filter(function (action) {
        return action && typeof action === "object" && typeof action.type === "string";
      });
    }
    if (notice && notice.action && typeof notice.action.type === "string") {
      return [notice.action];
    }
    return [];
  }

  function createSeverityIcon(severity) {
    const holder = document.createElement("span");
    holder.className = "zirc-notice-icon";
    holder.setAttribute("aria-hidden", "true");
    const icons = window.zircIcons;
    if (icons && typeof icons.icon === "function") {
      try {
        const name = severity === "info" ? "info" : "warning";
        holder.appendChild(icons.icon(name, 16));
        return holder;
      } catch (_err) {
        // Fall through to the text glyph fallback.
      }
    }
    holder.textContent = severity === "info" ? "i" : "!";
    return holder;
  }

  function fillNoticeCard(card, notice, onAction, onDismiss) {
    const data = notice && typeof notice === "object" ? notice : {};
    const severity = normalizeNoticeSeverity(data.severity);
    // contract: is-info is-warn is-error is-kick
    card.className =
      "zirc-notice is-" +
      severity +
      (data.kind === "kick" ? " is-kick" : "");
    if (severity === "error") {
      card.setAttribute("role", "alert");
      card.setAttribute("aria-live", "assertive");
    } else {
      card.setAttribute("role", "group");
      card.removeAttribute("aria-live");
    }
    card.setAttribute("aria-atomic", "true");

    while (card.firstChild) card.removeChild(card.firstChild);

    const icon = createSeverityIcon(severity);
    card.appendChild(icon);

    const content = document.createElement("div");
    content.className = "zirc-notice-content";
    card.appendChild(content);

    const header = document.createElement("div");
    header.className = "zirc-notice-header";
    content.appendChild(header);

    const title = document.createElement("strong");
    title.className = "zirc-notice-title";
    title.textContent = data.title || t("notice.default_title");
    header.appendChild(title);

    const closeBtn = document.createElement("button");
    closeBtn.type = "button";
    closeBtn.className = "zirc-notice-close";
    closeBtn.textContent = "\u00d7";
    closeBtn.setAttribute("aria-label", t("notice.close"));
    closeBtn.title = t("notice.close");
    closeBtn.addEventListener("click", function () {
      if (typeof onDismiss === "function") {
        onDismiss(data);
      } else if (card.parentNode) {
        card.parentNode.removeChild(card);
      }
    });
    header.appendChild(closeBtn);

    const body = document.createElement("p");
    body.className = "zirc-notice-body";
    body.textContent = data.body || data.message || "";
    content.appendChild(body);

    let countdownEl = null;
    if (data.countdown && typeof data.countdown === "object") {
      countdownEl = document.createElement("span");
      countdownEl.className = "zirc-notice-countdown";
      // Ticking text is hidden from assistive tech to avoid live-region spam.
      countdownEl.setAttribute("aria-hidden", "true");
      const seconds = Number.isFinite(Number(data.countdown.seconds))
        ? Math.max(0, Math.ceil(Number(data.countdown.seconds)))
        : 0;
      countdownEl.textContent =
        seconds > 0
          ? t("notice.reconnect_in", { seconds: seconds })
          : t("notice.reconnect_pending");
      content.appendChild(countdownEl);
    }

    const actions = noticeActionsOf(data);
    let detailsEl = null;
    if (actions.length > 0) {
      const actionsRow = document.createElement("div");
      actionsRow.className = "zirc-notice-actions";
      content.appendChild(actionsRow);
      actions.forEach(function (action, index) {
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "zirc-notice-action";
        if (index > 0) btn.classList.add("is-secondary");
        btn.textContent = noticeActionLabel(action);
        if (action.type === "details") {
          const detailsText =
            typeof data.details === "string" && data.details.length > 0
              ? data.details
              : data.body || "";
          detailsEl = document.createElement("p");
          detailsEl.className = "zirc-notice-details";
          detailsEl.hidden = true;
          detailsEl.textContent = detailsText;
          content.appendChild(detailsEl);
          btn.setAttribute("aria-expanded", "false");
          btn.addEventListener("click", function () {
            const nextHidden = !detailsEl.hidden;
            detailsEl.hidden = nextHidden;
            btn.setAttribute("aria-expanded", nextHidden ? "false" : "true");
          });
          actionsRow.appendChild(btn);
          return;
        }
        btn.addEventListener("click", function () {
          if (typeof onAction === "function") onAction(action, data);
        });
        actionsRow.appendChild(btn);
      });
    }

    card.__zircNotice = { severity: severity, countdownEl: countdownEl };
    return card;
  }

  /**
   * Renders a human-friendly notice card with severity icon, body text,
   * 1-click actions and a close (`x`) button. Uses only safe DOM APIs.
   */
  function renderNoticeCard(notice, onAction, onDismiss) {
    const card = document.createElement("article");
    fillNoticeCard(card, notice, onAction, onDismiss);
    return card;
  }

  /**
   * Re-renders an existing notice card in place (keeps DOM node and a11y role).
   */
  function updateNoticeCard(card, notice, onAction, onDismiss) {
    if (!card) return null;
    return fillNoticeCard(card, notice, onAction, onDismiss);
  }

  window.zircOnboarding = Object.freeze({
    PRESETS,
    mountOnboarding,
    unmountOnboarding,
    setConnectionError,
    clearConnectionError,
    showShortcutsHint,
    hideShortcutsHint,
    avatarForNick,
    renderNoticeCard,
    updateNoticeCard,
  });
})();
