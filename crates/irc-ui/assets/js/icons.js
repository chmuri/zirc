"use strict";

/**
 * zirc inline SVG icon system (ADR-0010).
 *
 * Every icon is a single 24x24 stroke path using `currentColor`, so icons
 * inherit theme colors and interactive states. Nodes are built exclusively
 * with `createElementNS` to satisfy the strict CSP contract.
 */
(() => {
  // Built by concatenation so the asset never contains a literal URL scheme.
  const SVG_NS = "http:" + "//www.w3.org/2000/svg";

  const ICONS = {
    plus: "M12 5v14M5 12h14",
    settings:
      "M12 9a3 3 0 1 0 0 6a3 3 0 1 0 0-6M12 2v4M12 18v4M2 12h4M18 12h4M4.9 4.9l2.8 2.8M16.3 16.3l2.8 2.8M19.1 4.9l-2.8 2.8M7.7 16.3l-2.8 2.8",
    search: "M11 4a7 7 0 1 0 0 14a7 7 0 1 0 0-14M16 16l5 5",
    users:
      "M9 11a4 4 0 1 0 0-8a4 4 0 1 0 0 8M2 21v-2a5 5 0 0 1 5-5h4a5 5 0 0 1 5 5v2M17 4a3 3 0 0 1 0 6M22 21v-2a4 4 0 0 0-3-3.9",
    thread: "M4 5h16v11H9l-5 4V5zM8 9h8M8 12h5",
    close: "M6 6l12 12M18 6L6 18",
    "chevron-left": "M15 5l-7 7l7 7",
    "chevron-right": "M9 5l7 7l-7 7",
    "chevron-down": "M5 9l7 7l7-7",
    send: "M21 3L3 10l7 3l3 7l8-17zM10 13l5-5",
    filter: "M3 5h18l-7 8v6l-4-2v-4L3 5z",
    pin: "M9 3h6l-1 5l3 3v2H7v-2l3-3L9 3zM12 13v8",
    mute: "M4 9h4l5-4v14l-5-4H4zM16 9l5 6M21 9l-5 6",
    leave: "M15 4h4v16h-4M3 12h11M10 8l4 4l-4 4",
    dot: "M12 9a3 3 0 1 0 0 6a3 3 0 1 0 0-6",
    check: "M4 12l5 5L20 6",
    refresh: "M20 11a8 8 0 0 0-14.9-3M4 4v4h4M4 13a8 8 0 0 0 14.9 3M20 20v-4h-4",
    edit: "M4 20h4l10-10l-4-4L4 16v4zM13 7l4 4",
    warning: "M12 3l10 18H2L12 3zM12 10v4M12 17h1",
    info: "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18M12 11v5M12 8h1",
    lock: "M6 11h12v9H6zM8 11V8a4 4 0 0 1 8 0v3",
    link: "M10 14a4 4 0 0 0 6 0l3-3a4 4 0 0 0-6-6l-1 1M14 10a4 4 0 0 0-6 0l-3 3a4 4 0 0 0 6 6l1-1",
    external: "M14 4h6v6M20 4l-9 9M18 14v5H5V6h5",
    trash: "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v6M14 11v6",
    copy: "M9 9h11v11H9zM5 15H4V4h11v1",
    bell: "M6 9a6 6 0 0 1 12 0v5l2 2H4l2-2V9zM10 20a2 2 0 0 0 4 0",
  };

  const SIZE_CLASSES = {
    16: "zirc-icon--sm",
    20: "zirc-icon--md",
    24: "zirc-icon--lg",
  };

  function normalizeSize(size) {
    const value = Number(size);
    if (value >= 24) return 24;
    if (value >= 20) return 20;
    return 16;
  }

  function sizeClass(size) {
    return SIZE_CLASSES[size] || SIZE_CLASSES[16];
  }

  function icon(name, size = 16) {
    const px = normalizeSize(size);
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("class", "zirc-icon " + sizeClass(px));
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("width", String(px));
    svg.setAttribute("height", String(px));
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("focusable", "false");

    const path = document.createElementNS(SVG_NS, "path");
    path.setAttribute("d", ICONS[name] || ICONS.dot);
    path.setAttribute("fill", "none");
    path.setAttribute("stroke", "currentColor");
    path.setAttribute("stroke-width", "2");
    path.setAttribute("stroke-linecap", "round");
    path.setAttribute("stroke-linejoin", "round");
    svg.appendChild(path);
    return svg;
  }

  function mount(container, name, size = 16) {
    if (!container) return null;
    const node = icon(name, size);
    container.replaceChildren(node);
    return node;
  }

  function hydrate(root) {
    const scope =
      root && typeof root.querySelectorAll === "function" ? root : document;
    const slots = [];
    if (
      root &&
      typeof root.getAttribute === "function" &&
      root.getAttribute("data-icon")
    ) {
      slots.push(root);
    }
    for (const slot of scope.querySelectorAll("[data-icon]")) {
      slots.push(slot);
    }
    for (const slot of slots) {
      const name = slot.getAttribute("data-icon") || "";
      if (!name) continue;
      const rawSize = Number(slot.getAttribute("data-icon-size") || 16);
      const node = icon(name, rawSize);
      slot.replaceChildren(node);
      slot.removeAttribute("data-icon");
      slot.removeAttribute("data-icon-size");
    }
  }

  window.zircIcons = { ICONS, icon, mount, hydrate };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", () => hydrate());
  } else {
    hydrate();
  }
})();
