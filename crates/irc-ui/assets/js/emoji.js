"use strict";

(function () {
  const EMOJIS = window.zircEmojiCatalog && Array.isArray(window.zircEmojiCatalog.entries)
    ? window.zircEmojiCatalog.entries
    : [];

  let lastTrigger = null;
  const options = { jumbo: true, showNsfw: false, autoAscii: false };
  let customPacks = [];
  let reactionTargetMsgId = null;
  let recentAliases = [];
  let favoriteAliases = [];

  window.zircEmoji = {
    getOptions: function () { return Object.assign({}, options); },
    openReactionPicker: function (msgId) {
      reactionTargetMsgId = typeof msgId === "string" ? msgId : null;
      const panel = document.getElementById("emoji-picker");
      const search = document.getElementById("emoji-picker-search");
      if (panel) panel.hidden = false;
      if (search) search.focus();
      if (typeof search === "object" && search) {
        search.dispatchEvent(new Event("input", { bubbles: true }));
      }
    },
    setEmojiState: function (state) {
      if (!state || typeof state !== "object") return;
      recentAliases = Array.isArray(state.recent) ? state.recent.slice(0, 32) : [];
      favoriteAliases = Array.isArray(state.favorites) ? state.favorites.slice(0, 32) : [];
    },
    setCustomPacks: function (packs) {
      if (!Array.isArray(packs)) { customPacks = []; return; }
      customPacks = packs.filter(function (pack) {
        return pack && typeof pack.id === "string" && Array.isArray(pack.entries);
      }).slice(0, 16);
    },
    setOptions: function (patch) {
      if (!patch || typeof patch !== "object") return;
      if (typeof patch.jumbo === "boolean") options.jumbo = patch.jumbo;
      if (typeof patch.showNsfw === "boolean") options.showNsfw = patch.showNsfw;
      if (typeof patch.autoAscii === "boolean") options.autoAscii = patch.autoAscii;
    },
  };

  function onReady() {
    const button = document.getElementById("btn-open-emoji-picker");
    const panel = document.getElementById("emoji-picker");
    const close = document.getElementById("emoji-picker-close");
    const search = document.getElementById("emoji-picker-search");
    const grid = document.getElementById("emoji-picker-grid");
    if (!button || !panel || !close || !search || !grid) return;

    function render(query) {
      grid.textContent = "";
      const normalized = String(query || "").trim().toLowerCase();
      let count = 0;
      for (const entry of EMOJIS) {
        if (entry.nsfw && !options.showNsfw) continue;
        const haystack = (entry.alias + " " + entry.category + " " + entry.tags).toLowerCase();
        if (normalized && !haystack.includes(normalized)) continue;
        const item = document.createElement("button");
        item.type = "button";
        item.className = "zirc-emoji-picker-item";
        item.setAttribute("role", "option");
        item.setAttribute("aria-label", ":" + entry.alias + ": " + entry.category);
        item.textContent = entry.sequence;
        item.addEventListener("click", function () {
          if (reactionTargetMsgId) {
            document.dispatchEvent(new CustomEvent("zirc:bridge-out", { detail: {
              type: "ToggleReaction",
              msgId: reactionTargetMsgId,
              emoji: entry.sequence,
            } }));
            reactionTargetMsgId = null;
          } else {
            insertText(entry.sequence);
          }
          recordAlias(entry.alias);
          panel.hidden = true;
          button.focus();
        });
        grid.appendChild(item);
        count += 1;
        if (count >= (normalized ? 200 : 512)) break;
      }
      for (const pack of customPacks) {
        if (pack.nsfw && !options.showNsfw) continue;
        for (const entry of pack.entries.slice(0, 256)) {
          const haystack = (entry.alias + " " + entry.label).toLowerCase();
          if (normalized && !haystack.includes(normalized)) continue;
          const item = document.createElement("button");
          item.type = "button";
          item.className = "zirc-emoji-picker-item";
          item.setAttribute("role", "option");
          item.setAttribute("aria-label", ":" + entry.alias + ": custom");
          const img = document.createElement("img");
          img.alt = ":" + entry.alias + ":";
          img.src = "zirc://app/emoji/" + encodeURIComponent(String(entry.id));
          img.width = 28;
          img.height = 28;
          img.addEventListener("error", function () {
            item.textContent = ":" + entry.alias + ":";
          });
          item.appendChild(img);
          item.addEventListener("click", function () {
            insertText(":" + entry.alias + ":");
            recordAlias(entry.alias);
            panel.hidden = true;
            button.focus();
          });
          grid.appendChild(item);
          count += 1;
          if (count >= (normalized ? 200 : 512)) break;
        }
        if (count >= (normalized ? 200 : 512)) break;
      }
    }

    function recordAlias(alias) {
      if (typeof alias !== "string" || alias.length === 0 || alias.length > 64) return;
      recentAliases = [alias].concat(recentAliases.filter(function (item) { return item !== alias; })).slice(0, 32);
      if (typeof document.dispatchEvent === "function") {
        document.dispatchEvent(new CustomEvent("zirc:bridge-out", { detail: {
          type: "save_ui_state",
          payload: { emoji_recent: recentAliases, emoji_favorites: favoriteAliases },
        } }));
      }
    }

    function insertText(text) {
      const input = document.getElementById("composer-input") || lastTrigger;
      if (!input) return;
      const value = input.value || "";
      const start = typeof input.selectionStart === "number" ? input.selectionStart : value.length;
      const end = typeof input.selectionEnd === "number" ? input.selectionEnd : value.length;
      input.value = value.slice(0, start) + text + value.slice(end);
      const caret = start + text.length;
      if (typeof input.setSelectionRange === "function") input.setSelectionRange(caret, caret);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    }

    button.addEventListener("click", function () {
      lastTrigger = document.getElementById("composer-input");
      panel.hidden = false;
      render(search.value);
      search.focus();
    });
    close.addEventListener("click", function () {
      panel.hidden = true;
      button.focus();
    });
    search.addEventListener("input", function () { render(search.value); });
    document.addEventListener("keydown", function (event) {
      if (event.key === "Escape" && !panel.hidden) {
        panel.hidden = true;
        button.focus();
      }
    });
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", onReady);
  } else {
    onReady();
  }
})();
