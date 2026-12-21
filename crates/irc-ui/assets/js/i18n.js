// i18n: TASK-10.01
/**
 * zirc lightweight i18n layer (ADR-0007).
 *
 * Dictionaries are embedded JS assets (`i18n/pl.js`, `i18n/en.js`) that
 * register themselves on `window.zircI18nDictionaries` before this script runs.
 * No network access, no HTML sinks, no WebView storage.
 *
 * Key conventions:
 * - Flat `section.key` identifiers.
 * - Placeholders use `{name}` and are substituted as plain text; callers insert
 *   the result via `textContent`/`setAttribute` only.
 * - Plurals use sibling keys with `_one`, `_few`, `_many`, `_other` suffixes.
 *   `t("some.key", { count: n })` selects the proper form via `Intl.PluralRules`
 *   when available, with a small deterministic fallback for PL/EN.
 * - Static HTML opt-in attributes: `data-i18n` (textContent),
 *   `data-i18n-placeholder`, `data-i18n-aria-label`, `data-i18n-title`,
 *   `data-i18n-label`, `data-i18n-alt`. Elements marked `data-i18n-skip` are
 *   never overwritten. Dynamic nodes are updated by their components on
 *   `zirc:locale-changed`.
 */
(function () {
  "use strict";

  const DEFAULT_LOCALE = "pl";
  const FALLBACK_LOCALE = "en";
  const SUPPORTED_LOCALES = ["pl", "en"];

  let currentLocale = DEFAULT_LOCALE;

  function normalizeLocale(lang) {
    const raw = typeof lang === "string" ? lang.trim().toLowerCase() : "";
    if (!raw) return DEFAULT_LOCALE;
    for (let i = 0; i < SUPPORTED_LOCALES.length; i += 1) {
      const candidate = SUPPORTED_LOCALES[i];
      if (raw === candidate || raw.indexOf(candidate + "-") === 0 || raw.indexOf(candidate + "_") === 0) {
        return candidate;
      }
    }
    return DEFAULT_LOCALE;
  }

  function allDictionaries() {
    const dicts = window.zircI18nDictionaries;
    return dicts && typeof dicts === "object" ? dicts : {};
  }

  function dictionaryFor(locale) {
    const dict = allDictionaries()[locale];
    return dict && typeof dict === "object" ? dict : {};
  }

  function hasOwn(obj, key) {
    return Boolean(obj) && Object.prototype.hasOwnProperty.call(obj, key);
  }

  function pluralCategory(count, locale) {
    if (typeof Intl !== "undefined" && Intl && typeof Intl.PluralRules === "function") {
      try {
        const rules = new Intl.PluralRules(locale);
        const category = rules.select(count);
        if (
          category === "one" ||
          category === "few" ||
          category === "many" ||
          category === "other" ||
          category === "zero" ||
          category === "two"
        ) {
          return category;
        }
      } catch (_err) {
        // Fall through to the deterministic rules below.
      }
    }
    if (locale === "pl") {
      const mod10 = count % 10;
      const mod100 = count % 100;
      if (count === 1) return "one";
      if (mod10 >= 2 && mod10 <= 4 && (mod100 < 12 || mod100 > 14)) return "few";
      return "many";
    }
    return count === 1 ? "one" : "other";
  }

  function pluralSuffixes(category, locale) {
    if (locale === "pl") {
      if (category === "one") return ["one", "other", "few", "many"];
      if (category === "few") return ["few", "other", "many", "one"];
      return ["many", "other", "few", "one"];
    }
    if (category === "one") return ["one", "other"];
    return ["other", "one", "many", "few"];
  }

  function lookup(locale, key, count) {
    const dict = dictionaryFor(locale);
    if (count !== undefined && count !== null) {
      const numeric = Number(count);
      const parsed = Number.isFinite(numeric)
        ? Math.abs(numeric)
        : Number.parseFloat(String(count));
      if (Number.isFinite(parsed)) {
        const category = pluralCategory(parsed, locale);
        const suffixes = pluralSuffixes(category, locale);
        for (let i = 0; i < suffixes.length; i += 1) {
          const candidate = key + "_" + suffixes[i];
          if (hasOwn(dict, candidate)) return dict[candidate];
        }
      }
    }
    if (hasOwn(dict, key)) return dict[key];
    return undefined;
  }

  function interpolate(template, params) {
    if (typeof template !== "string") return "";
    if (!params || typeof params !== "object") return template;
    return template.replace(/\{([A-Za-z0-9_]+)\}/g, function (match, name) {
      if (!hasOwn(params, name)) return match;
      const value = params[name];
      if (value === undefined || value === null) return match;
      return String(value);
    });
  }

  function resolveRaw(key, params) {
    if (typeof key !== "string" || key.length === 0) return "";
    const hasCount =
      params && typeof params === "object" && hasOwn(params, "count") && params.count !== undefined && params.count !== null;
    const count = hasCount ? params.count : undefined;
    let value = lookup(currentLocale, key, count);
    if (value === undefined && currentLocale !== FALLBACK_LOCALE) {
      value = lookup(FALLBACK_LOCALE, key, count);
    }
    if (value === undefined) return key;
    return interpolate(String(value), params);
  }

  function t(key, params) {
    return resolveRaw(key, params);
  }

  function has(key) {
    if (typeof key !== "string" || key.length === 0) return false;
    if (hasOwn(dictionaryFor(currentLocale), key)) return true;
    return hasOwn(dictionaryFor(FALLBACK_LOCALE), key);
  }

  function applyAttribute(root, selector, attribute, keyAttribute) {
    if (!root || typeof root.querySelectorAll !== "function") return;
    const nodes = root.querySelectorAll("[" + selector + "]");
    for (let i = 0; i < nodes.length; i += 1) {
      const node = nodes[i];
      if (!node || typeof node.getAttribute !== "function") continue;
      if (typeof node.hasAttribute === "function" && node.hasAttribute("data-i18n-skip")) continue;
      const key = node.getAttribute(selector || keyAttribute);
      if (!key) continue;
      const value = t(key);
      if (attribute === "text") node.textContent = value;
      else if (typeof node.setAttribute === "function") node.setAttribute(attribute, value);
    }
  }

  function applyStatic(root) {
    const scope = root || (typeof document !== "undefined" ? document : null);
    if (!scope) return;
    if (typeof scope.querySelectorAll !== "function") return;
    applyAttribute(scope, "data-i18n", "text");
    applyAttribute(scope, "data-i18n-placeholder", "placeholder");
    applyAttribute(scope, "data-i18n-aria-label", "aria-label");
    applyAttribute(scope, "data-i18n-title", "title");
    applyAttribute(scope, "data-i18n-label", "label");
    applyAttribute(scope, "data-i18n-alt", "alt");
  }

  function setLocale(lang) {
    const next = normalizeLocale(lang);
    currentLocale = next;
    if (typeof document !== "undefined" && document.documentElement) {
      document.documentElement.setAttribute("lang", next);
      applyStatic(document);
    }
    if (typeof document !== "undefined" && typeof CustomEvent === "function") {
      try {
        document.dispatchEvent(new CustomEvent("zirc:locale-changed", { detail: { locale: next } }));
      } catch (_err) {
        // Locale still changed even if a restricted DOM rejects CustomEvent.
      }
    }
    return next;
  }

  function getLocale() {
    return currentLocale;
  }

  const initialLang =
    typeof document !== "undefined" && document.documentElement
      ? document.documentElement.getAttribute("lang")
      : DEFAULT_LOCALE;
  currentLocale = normalizeLocale(initialLang);

  const api = {
    t: t,
    has: has,
    setLocale: setLocale,
    getLocale: getLocale,
    applyStatic: applyStatic,
  };
  Object.defineProperty(api, "locale", {
    enumerable: true,
    get: function () {
      return currentLocale;
    },
  });

  window.zircI18n = api;

  if (typeof document !== "undefined") {
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", function () {
        applyStatic(document);
      });
    } else {
      applyStatic(document);
    }
  }
})();
