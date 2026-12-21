"use strict";

/**
 * zirc reusable context menu component (DECISIONS D4).
 *
 * Public API (frozen on `window.zircContextMenu`):
 *   open(items, anchorRect) -> boolean
 *     items: array of entries:
 *       { label: string, icon?: string, action: Function, disabled?: boolean, danger?: boolean }
 *       { separator: true }
 *     anchorRect: DOMRect-like object ({ left, top, right, bottom }), a point
 *       ({ left, top } or { x, y }) or a DOM Element (its bounding rect is used).
 *       The menu is positioned `fixed` relative to the viewport and clamped so
 *       it never leaves the viewport (including 800x600 and the sidebar drawer).
 *   close()
 *     Closes the menu and restores focus to the element that was focused when
 *     it opened (usually the trigger button).
 *   isOpen() -> boolean
 *
 * Behavior:
 *   - Opening a menu closes any previously open menu.
 *   - Items are built exclusively with createElement/textContent (no HTML sinks).
 *   - Keyboard: ArrowUp/ArrowDown cycle enabled items, Home/End jump, Tab is
 *     trapped inside the menu, Enter/Space activate, Escape closes and restores
 *     focus, click/tap outside closes, resize/blur close.
 *   - Disabled items stay visible with aria-disabled="true", are skipped by
 *     keyboard navigation and never invoke their action.
 */
(() => {

  function t(key, params) {
    const i18n = window.zircI18n;
    return i18n && typeof i18n.t === "function" ? i18n.t(key, params) : key;
  }
  const VIEWPORT_MARGIN = 8;
  const MENU_ID = "zirc-context-menu";

  let menuEl = null;
  let entries = [];
  let activeEntry = -1;
  let previousFocus = null;
  let triggerEl = null;
  let expandedTrigger = null;
  let listenersAttached = false;

  function asNumber(value, fallback) {
    const parsed = typeof value === "number" ? value : Number(value);
    return Number.isFinite(parsed) ? parsed : fallback;
  }

  function normalizeRect(anchor) {
    if (!anchor) {
      return { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };
    }
    if (typeof anchor.getBoundingClientRect === "function") {
      const rect = anchor.getBoundingClientRect() || {};
      const left = asNumber(rect.left, 0);
      const top = asNumber(rect.top, 0);
      const width = asNumber(rect.width, asNumber(rect.right, left) - left);
      const height = asNumber(rect.height, asNumber(rect.bottom, top) - top);
      return {
        left,
        top,
        right: asNumber(rect.right, left + width),
        bottom: asNumber(rect.bottom, top + height),
        width,
        height,
      };
    }
    const left = asNumber(
      anchor.left !== undefined ? anchor.left : anchor.x,
      0
    );
    const top = asNumber(
      anchor.top !== undefined ? anchor.top : anchor.y,
      0
    );
    const width = asNumber(
      anchor.width,
      asNumber(anchor.right, left) - left
    );
    const height = asNumber(
      anchor.height,
      asNumber(anchor.bottom, top) - top
    );
    return {
      left,
      top,
      right: asNumber(anchor.right, left + width),
      bottom: asNumber(anchor.bottom, top + height),
      width,
      height,
    };
  }

  function viewportSize() {
    const docEl = document.documentElement;
    const width =
      asNumber(window.innerWidth, 0) ||
      asNumber(docEl && docEl.clientWidth, 0) ||
      800;
    const height =
      asNumber(window.innerHeight, 0) ||
      asNumber(docEl && docEl.clientHeight, 0) ||
      600;
    return { width, height };
  }

  function positionMenu(menu, anchor) {
    const rect = normalizeRect(anchor);
    const isPoint = rect.width === 0 && rect.height === 0;
    const viewport = viewportSize();

    let measured = { width: 0, height: 0 };
    if (typeof menu.getBoundingClientRect === "function") {
      measured = menu.getBoundingClientRect() || measured;
    }
    const width = asNumber(measured.width, 0) || asNumber(menu.offsetWidth, 0) || 200;
    const height = asNumber(measured.height, 0) || asNumber(menu.offsetHeight, 0) || 0;

    const maxLeft = Math.max(
      VIEWPORT_MARGIN,
      viewport.width - width - VIEWPORT_MARGIN
    );
    const maxTop = Math.max(
      VIEWPORT_MARGIN,
      viewport.height - height - VIEWPORT_MARGIN
    );

    let left = isPoint ? rect.left : rect.left;
    let top = isPoint ? rect.top : rect.bottom + 2;
    if (!isPoint && top + height > viewport.height - VIEWPORT_MARGIN) {
      const above = rect.top - height - 2;
      if (above >= VIEWPORT_MARGIN) top = above;
    }

    left = Math.min(maxLeft, Math.max(VIEWPORT_MARGIN, left));
    top = Math.min(maxTop, Math.max(VIEWPORT_MARGIN, top));

    menu.style.left = `${Math.round(left)}px`;
    menu.style.top = `${Math.round(top)}px`;
    return { left: Math.round(left), top: Math.round(top) };
  }

  function enabledIndices() {
    const out = [];
    for (let i = 0; i < entries.length; i += 1) {
      if (!entries[i].disabled) out.push(i);
    }
    return out;
  }

  function syncRoving() {
    for (let i = 0; i < entries.length; i += 1) {
      const entry = entries[i];
      if (!entry.button) continue;
      const selected = i === activeEntry && !entry.disabled;
      entry.button.setAttribute("tabindex", selected ? "0" : "-1");
    }
  }

  function focusEntry(index) {
    const entry = entries[index];
    if (!entry || entry.disabled || !entry.button) return;
    activeEntry = index;
    syncRoving();
    if (typeof entry.button.focus === "function") {
      entry.button.focus();
    }
  }

  function focusFirst() {
    const enabled = enabledIndices();
    if (enabled.length > 0) {
      focusEntry(enabled[0]);
      return;
    }
    activeEntry = -1;
    syncRoving();
    if (menuEl && typeof menuEl.focus === "function") menuEl.focus();
  }

  function focusLast() {
    const enabled = enabledIndices();
    if (enabled.length > 0) {
      focusEntry(enabled[enabled.length - 1]);
    } else {
      focusFirst();
    }
  }

  function moveFocus(delta) {
    const enabled = enabledIndices();
    if (enabled.length === 0) {
      focusFirst();
      return;
    }
    const current = enabled.indexOf(activeEntry);
    let nextPos;
    if (current === -1) {
      nextPos = delta >= 0 ? 0 : enabled.length - 1;
    } else {
      nextPos = (current + delta + enabled.length) % enabled.length;
    }
    focusEntry(enabled[nextPos]);
  }

  function activateEntry(index) {
    const entry = entries[index];
    if (!entry || entry.disabled) return;
    const action = entry.action;
    closeMenu(true);
    if (typeof action === "function") action();
  }

  function setExpanded(trigger, expanded) {
    if (!trigger || typeof trigger.setAttribute !== "function") return;
    let hasPopup = false;
    if (typeof trigger.getAttribute === "function") {
      hasPopup = trigger.getAttribute("aria-haspopup") === "menu";
    }
    if (!hasPopup) return;
    trigger.setAttribute("aria-expanded", expanded ? "true" : "false");
  }

  function onDocumentKeyDown(event) {
    if (!menuEl || !event) return;
    const key = event.key;
    if (key === "Escape" || key === "Esc") {
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      closeMenu(true);
      return;
    }
    if (key === "ArrowDown") {
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      moveFocus(1);
      return;
    }
    if (key === "ArrowUp") {
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      moveFocus(-1);
      return;
    }
    if (key === "Home") {
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      focusFirst();
      return;
    }
    if (key === "End") {
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      focusLast();
      return;
    }
    if (key === "Tab") {
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      moveFocus(event.shiftKey ? -1 : 1);
      return;
    }
    if (key === "Enter" || key === " " || key === "Spacebar") {
      const inside =
        typeof menuEl.contains === "function" &&
        menuEl.contains(document.activeElement);
      if (!inside && document.activeElement !== menuEl) return;
      if (typeof event.preventDefault === "function") event.preventDefault();
      if (typeof event.stopPropagation === "function") event.stopPropagation();
      activateEntry(activeEntry);
    }
  }

  function isInsideMenu(target) {
    if (!menuEl || !target) return false;
    if (target === menuEl) return true;
    if (typeof menuEl.contains === "function" && menuEl.contains(target)) {
      return true;
    }
    return false;
  }

  function isTriggerTarget(target) {
    if (!triggerEl || !target) return false;
    if (target === triggerEl) return true;
    return (
      typeof triggerEl.contains === "function" && triggerEl.contains(target)
    );
  }

  function onDocumentPointerDown(event) {
    if (!menuEl) return;
    const target = event ? event.target : null;
    if (isInsideMenu(target)) return;
    if (isTriggerTarget(target)) return;
    closeMenu(false);
  }

  function onWindowCloseRequest() {
    if (!menuEl) return;
    closeMenu(false);
  }

  function attachListeners() {
    if (listenersAttached) return;
    document.addEventListener("keydown", onDocumentKeyDown, true);
    document.addEventListener("pointerdown", onDocumentPointerDown, true);
    document.addEventListener("mousedown", onDocumentPointerDown, true);
    document.addEventListener("touchstart", onDocumentPointerDown, true);
    document.addEventListener("click", onDocumentPointerDown, true);
    window.addEventListener("resize", onWindowCloseRequest);
    window.addEventListener("blur", onWindowCloseRequest);
    listenersAttached = true;
  }

  function detachListeners() {
    if (!listenersAttached) return;
    document.removeEventListener("keydown", onDocumentKeyDown, true);
    document.removeEventListener("pointerdown", onDocumentPointerDown, true);
    document.removeEventListener("mousedown", onDocumentPointerDown, true);
    document.removeEventListener("touchstart", onDocumentPointerDown, true);
    document.removeEventListener("click", onDocumentPointerDown, true);
    window.removeEventListener("resize", onWindowCloseRequest);
    window.removeEventListener("blur", onWindowCloseRequest);
    listenersAttached = false;
  }

  function appendIcon(button, iconName) {
    const icons = window.zircIcons;
    if (!icons || typeof icons.icon !== "function") return;
    const wrap = document.createElement("span");
    wrap.className = "zirc-context-menu-icon";
    wrap.setAttribute("aria-hidden", "true");
    wrap.appendChild(icons.icon(iconName, 16));
    button.appendChild(wrap);
  }

  function buildMenu(items) {
    const menu = document.createElement("div");
    menu.className = "zirc-context-menu";
    menu.id = MENU_ID;
    menu.setAttribute("role", "menu");
    menu.setAttribute("tabindex", "-1");
    menu.setAttribute("aria-label", t("context_menu.aria"));
    menu.style.visibility = "hidden";

    const builtEntries = [];
    for (const item of items) {
      if (!item || typeof item !== "object") continue;
      if (item.separator === true) {
        const sep = document.createElement("div");
        sep.className = "zirc-context-menu-separator";
        sep.setAttribute("role", "separator");
        menu.appendChild(sep);
        continue;
      }
      if (typeof item.label !== "string" || item.label.length === 0) continue;

      const disabled = Boolean(item.disabled);
      const button = document.createElement("button");
      button.type = "button";
      button.className = "zirc-context-menu-item";
      button.setAttribute("role", "menuitem");
      button.setAttribute("tabindex", "-1");
      if (item.danger) button.classList.add("is-danger");
      if (disabled) {
        button.setAttribute("aria-disabled", "true");
      } else {
        button.setAttribute("aria-disabled", "false");
      }

      if (item.icon) appendIcon(button, item.icon);
      const label = document.createElement("span");
      label.className = "zirc-context-menu-label";
      label.textContent = item.label;
      button.appendChild(label);

      const index = builtEntries.length;
      builtEntries.push({
        button,
        disabled,
        action: item.action,
      });

      button.addEventListener("click", (event) => {
        if (typeof event.stopPropagation === "function") event.stopPropagation();
        if (entries[index] && entries[index].disabled) return;
        activateEntry(index);
      });
      button.addEventListener("focus", () => {
        if (entries[index] && !entries[index].disabled) {
          activeEntry = index;
          syncRoving();
        }
      });

      menu.appendChild(button);
    }

    return { menu, builtEntries };
  }

  function open(items, anchorRect) {
    if (!Array.isArray(items) || items.length === 0) return false;
    const savedPreviousFocus = previousFocus;
    closeMenu(false);

    const built = buildMenu(items);
    if (built.builtEntries.length === 0) {
      return false;
    }

    let focusCandidate = document.activeElement;
    if (
      !focusCandidate ||
      focusCandidate === document.body ||
      focusCandidate === document.documentElement ||
      (typeof document.contains === "function" &&
        !document.contains(focusCandidate))
    ) {
      focusCandidate = savedPreviousFocus;
    }
    previousFocus = focusCandidate || null;
    triggerEl = previousFocus;
    expandedTrigger =
      previousFocus &&
      typeof previousFocus.getAttribute === "function" &&
      previousFocus.getAttribute("aria-haspopup") === "menu"
        ? previousFocus
        : null;
    setExpanded(expandedTrigger, true);

    menuEl = built.menu;
    entries = built.builtEntries;
    activeEntry = -1;

    document.body.appendChild(menuEl);
    positionMenu(menuEl, anchorRect);
    menuEl.style.visibility = "";
    attachListeners();
    focusFirst();
    return true;
  }

  function closeMenu(restoreFocus) {
    const shouldRestore = restoreFocus !== false;
    const focusTarget = previousFocus;
    const expanded = expandedTrigger;

    detachListeners();
    if (menuEl && menuEl.parentNode) {
      menuEl.parentNode.removeChild(menuEl);
    }
    menuEl = null;
    entries = [];
    activeEntry = -1;
    previousFocus = null;
    triggerEl = null;
    expandedTrigger = null;

    setExpanded(expanded, false);

    if (
      shouldRestore &&
      focusTarget &&
      typeof focusTarget.focus === "function" &&
      (typeof document.contains !== "function" ||
        document.contains(focusTarget))
    ) {
      try {
        focusTarget.focus();
      } catch (_err) {
        // Focus restoration is best-effort when the trigger is gone.
      }
    }
  }

  window.zircContextMenu = Object.freeze({
    open,
    close() {
      closeMenu(true);
    },
    isOpen() {
      return Boolean(menuEl);
    },
  });
})();
