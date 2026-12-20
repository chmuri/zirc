/**
 * First-run 3-step onboarding wizard and human-friendly notice cards for zirc.
 * Uses only safe DOM APIs (no HTML string injection).
 */
(function () {
  "use strict";

  const PRESETS = Object.freeze([
    Object.freeze({
      id: "libera",
      label: "Libera.Chat (TLS)",
      host: "irc.libera.chat",
      port: 6697,
      tls: true,
    }),
    Object.freeze({
      id: "oftc",
      label: "OFTC (TLS)",
      host: "irc.oftc.net",
      port: 6697,
      tls: true,
    }),
  ]);

  /**
   * Renders the 3-step onboarding wizard into `container`.
   * Step 1: Nickname
   * Step 2: Preset (Libera.Chat / OFTC TLS) or custom server
   * Step 3: Ready summary + Launch
   */
  function mountOnboarding(container, onComplete) {
    if (!container) return;

    const state = {
      step: 1,
      nick: "",
      presetId: "libera",
      host: PRESETS[0].host,
      port: PRESETS[0].port,
      tls: true,
    };

    function clear(el) {
      while (el.firstChild) el.removeChild(el.firstChild);
    }

    function render() {
      clear(container);

      const card = document.createElement("section");
      card.className = "onboarding-card";
      card.setAttribute("aria-label", "First-run setup wizard");

      const heading = document.createElement("h2");
      heading.textContent = "Step " + state.step + " of 3";
      card.appendChild(heading);

      if (state.step === 1) {
        const label = document.createElement("label");
        label.textContent = "Choose your nickname";
        const input = document.createElement("input");
        input.type = "text";
        input.maxLength = 32;
        input.value = state.nick;
        input.placeholder = "alice";
        input.addEventListener("input", function () {
          state.nick = input.value.trim();
        });
        label.appendChild(input);
        card.appendChild(label);

        const nextBtn = document.createElement("button");
        nextBtn.type = "button";
        nextBtn.textContent = "Next";
        nextBtn.addEventListener("click", function () {
          if (!state.nick) state.nick = "zirc-user";
          state.step = 2;
          render();
        });
        card.appendChild(nextBtn);
      } else if (state.step === 2) {
        PRESETS.forEach(function (preset) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.textContent = preset.label;
          btn.dataset.preset = preset.id;
          btn.addEventListener("click", function () {
            state.presetId = preset.id;
            state.host = preset.host;
            state.port = preset.port;
            state.tls = preset.tls;
          });
          card.appendChild(btn);
        });

        const hostInput = document.createElement("input");
        hostInput.type = "text";
        hostInput.value = state.host;
        hostInput.placeholder = "Custom server host";
        hostInput.addEventListener("input", function () {
          state.presetId = "custom";
          state.host = hostInput.value.trim();
        });
        card.appendChild(hostInput);

        const portInput = document.createElement("input");
        portInput.type = "number";
        portInput.min = "1";
        portInput.max = "65535";
        portInput.value = String(state.port);
        portInput.addEventListener("input", function () {
          const parsed = Number.parseInt(portInput.value, 10);
          if (parsed >= 1 && parsed <= 65535) state.port = parsed;
        });
        card.appendChild(portInput);

        const nav = document.createElement("div");
        const backBtn = document.createElement("button");
        backBtn.type = "button";
        backBtn.textContent = "Back";
        backBtn.addEventListener("click", function () {
          state.step = 1;
          render();
        });
        const nextBtn = document.createElement("button");
        nextBtn.type = "button";
        nextBtn.textContent = "Next";
        nextBtn.addEventListener("click", function () {
          state.step = 3;
          render();
        });
        nav.appendChild(backBtn);
        nav.appendChild(nextBtn);
        card.appendChild(nav);
      } else {
        const summary = document.createElement("p");
        summary.textContent =
          "Ready to connect as " +
          state.nick +
          " to " +
          state.host +
          ":" +
          state.port +
          (state.tls ? " (TLS)" : "");
        card.appendChild(summary);

        const launchBtn = document.createElement("button");
        launchBtn.type = "button";
        launchBtn.textContent = "Start chatting";
        launchBtn.addEventListener("click", function () {
          if (typeof onComplete === "function") {
            onComplete({
              nick: state.nick,
              presetId: state.presetId,
              host: state.host,
              port: state.port,
              tls: state.tls,
            });
          }
        });
        card.appendChild(launchBtn);
      }

      container.appendChild(card);
    }

    render();
  }

  /**
   * Renders a human-friendly notice card with an optional 1-click action button.
   */
  function renderNoticeCard(notice, onAction) {
    const card = document.createElement("article");
    card.className = "notice-card notice-" + (notice.severity || "info");
    card.setAttribute("role", "alert");

    const title = document.createElement("strong");
    title.textContent = notice.title || "Notice";
    card.appendChild(title);

    const body = document.createElement("p");
    body.textContent = notice.body || "";
    card.appendChild(body);

    if (notice.action && typeof notice.action.type === "string") {
      const btn = document.createElement("button");
      btn.type = "button";
      if (notice.action.type === "use_alternate_nick") {
        btn.textContent = "Use " + (notice.action.nick || "alternate nick");
      } else if (notice.action.type === "reconnect_now") {
        btn.textContent = "Reconnect now";
      } else if (notice.action.type === "edit_credentials") {
        btn.textContent = "Edit credentials";
      } else {
        btn.textContent = "Apply";
      }
      btn.addEventListener("click", function () {
        if (typeof onAction === "function") onAction(notice.action);
      });
      card.appendChild(btn);
    }

    return card;
  }

  window.zircOnboarding = Object.freeze({
    PRESETS,
    mountOnboarding,
    renderNoticeCard,
  });
})();
