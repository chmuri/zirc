/**
 * Global keyboard shortcuts and Ctrl+K Quick Switcher modal with focus trap.
 * Uses only safe DOM APIs (no HTML string injection).
 */
(function () {
  "use strict";

  let lastFocusedElement = null;
  let activeModal = null;

  function getFocusable(container) {
    return Array.prototype.slice.call(
      container.querySelectorAll(
        'button, input, select, textarea, [tabindex]:not([tabindex="-1"])'
      )
    );
  }

  function closeQuickSwitcher() {
    if (!activeModal) return;
    if (activeModal.parentNode) activeModal.parentNode.removeChild(activeModal);
    activeModal = null;
    if (lastFocusedElement && typeof lastFocusedElement.focus === "function") {
      lastFocusedElement.focus();
    }
    lastFocusedElement = null;
  }

  function openQuickSwitcher(items, onSelect) {
    if (activeModal) closeQuickSwitcher();
    lastFocusedElement = document.activeElement;

    const modal = document.createElement("div");
    modal.className = "quick-switcher-modal";
    modal.setAttribute("role", "dialog");
    modal.setAttribute("aria-modal", "true");
    modal.setAttribute("aria-label", "Quick switcher");

    const input = document.createElement("input");
    input.type = "text";
    input.placeholder = "Jump to channel or DM...";
    modal.appendChild(input);

    const list = document.createElement("div");
    list.setAttribute("role", "listbox");
    modal.appendChild(list);

    function renderItems(query) {
      while (list.firstChild) list.removeChild(list.firstChild);
      const q = (query || "").toLowerCase();
      (items || [])
        .filter(function (item) {
          return !q || String(item.label || "").toLowerCase().includes(q);
        })
        .forEach(function (item) {
          const btn = document.createElement("button");
          btn.type = "button";
          btn.setAttribute("role", "option");
          btn.textContent = String(item.label || "");
          btn.addEventListener("click", function () {
            closeQuickSwitcher();
            if (typeof onSelect === "function") onSelect(item);
          });
          list.appendChild(btn);
        });
    }

    input.addEventListener("input", function () {
      renderItems(input.value);
    });

    modal.addEventListener("keydown", function (ev) {
      if (ev.key === "Escape") {
        ev.preventDefault();
        closeQuickSwitcher();
        return;
      }
      if (ev.key === "Tab") {
        const focusable = getFocusable(modal);
        if (focusable.length === 0) return;
        const first = focusable[0];
        const last = focusable[focusable.length - 1];
        if (ev.shiftKey && document.activeElement === first) {
          ev.preventDefault();
          last.focus();
        } else if (!ev.shiftKey && document.activeElement === last) {
          ev.preventDefault();
          first.focus();
        }
      }
    });

    renderItems("");
    document.body.appendChild(modal);
    activeModal = modal;
    input.focus();
  }

  function installShortcuts(handlers) {
    const h = handlers || {};

    function emit(name, payload) {
      if (typeof h[name] === "function") h[name](payload);
    }

    document.addEventListener("keydown", function (ev) {
      const mod = ev.ctrlKey || ev.metaKey;

      if (mod && ev.key.toLowerCase() === "k") {
        ev.preventDefault();
        emit("quickSwitch");
        return;
      }
      if (mod && ev.key.toLowerCase() === "f") {
        ev.preventDefault();
        emit("search");
        return;
      }
      if (mod && ev.key.toLowerCase() === "b") {
        ev.preventDefault();
        emit("toggleSidebar");
        return;
      }
      if (mod && ev.key.toLowerCase() === "u") {
        ev.preventDefault();
        emit("toggleUserList");
        return;
      }
      if (mod && (ev.key === "+" || ev.key === "=")) {
        ev.preventDefault();
        emit("zoomIn");
        return;
      }
      if (mod && ev.key === "-") {
        ev.preventDefault();
        emit("zoomOut");
        return;
      }
      if (mod && ev.key === "0") {
        ev.preventDefault();
        emit("zoomReset");
        return;
      }
      if (ev.altKey && ev.shiftKey && ev.key === "ArrowUp") {
        ev.preventDefault();
        emit("prevUnreadChannel");
        return;
      }
      if (ev.altKey && ev.shiftKey && ev.key === "ArrowDown") {
        ev.preventDefault();
        emit("nextUnreadChannel");
        return;
      }
      if (ev.altKey && !ev.shiftKey && ev.key === "ArrowUp") {
        ev.preventDefault();
        emit("prevChannel");
        return;
      }
      if (ev.altKey && !ev.shiftKey && ev.key === "ArrowDown") {
        ev.preventDefault();
        emit("nextChannel");
        return;
      }
      if (ev.altKey && !ev.ctrlKey && !ev.metaKey && /^[1-9]$/.test(ev.key)) {
        ev.preventDefault();
        emit("selectChannelIndex", Number.parseInt(ev.key, 10));
        return;
      }
      if (ev.shiftKey && ev.key === "Escape") {
        ev.preventDefault();
        emit("markAllRead");
        return;
      }
      if (ev.key === "Escape") {
        closeQuickSwitcher();
        emit("escape");
      }
    });
  }

  window.zircShortcuts = Object.freeze({
    installShortcuts,
    openQuickSwitcher,
    closeQuickSwitcher,
  });
})();
