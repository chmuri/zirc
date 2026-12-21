//! Static accessibility (WCAG 2.2 AA) and RTL/Unicode checks for `irc-ui` assets.

#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;

fn assets_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets")
}

fn read_asset(rel: &str) -> String {
    let path = assets_dir().join(rel);
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()))
}

fn read_all_styles() -> String {
    let dir = assets_dir().join("styles");
    let mut combined = String::new();
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", dir.display()))
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("css"))
        .collect();
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let content = fs::read_to_string(entry.path())
            .unwrap_or_else(|err| panic!("failed to read {}: {err}", entry.path().display()));
        combined.push_str(&content);
        combined.push('\n');
    }
    combined
}

fn strip_css_comments(css: &str) -> String {
    let chars: Vec<char> = css.chars().collect();
    let mut out = String::with_capacity(css.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            out.push(' ');
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

fn rule_block(css: &str, selector: &str) -> String {
    let Some(start) = css.find(selector) else {
        return String::new();
    };
    let after = &css[start..];
    let Some(open) = after.find('{') else {
        return String::new();
    };
    let mut depth = 0usize;
    for (idx, ch) in after[open..].char_indices() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                return after[open..open + idx].to_owned();
            }
        }
    }
    String::new()
}

fn body_has_text_outside_tags(body: &str) -> bool {
    let mut text = String::new();
    let mut depth = 0usize;
    for ch in body.chars() {
        if ch == '<' {
            depth += 1;
        } else if ch == '>' {
            depth = depth.saturating_sub(1);
        } else if depth == 0 {
            text.push(ch);
        }
    }
    !text.trim().is_empty()
}

fn has_svg_button_without_label(html: &str) -> Option<String> {
    let mut rest = html;
    while let Some(pos) = rest.find("<button") {
        let after = &rest[pos..];
        let Some(tag_end) = after.find('>') else {
            break;
        };
        let tag = &after[..tag_end];
        let Some(close) = after.find("</button>") else {
            break;
        };
        let body = &after[tag_end..close];
        if body.contains("<svg")
            && !body_has_text_outside_tags(body)
            && !tag.contains("aria-label=")
        {
            return Some(tag.to_owned());
        }
        rest = &after[close + "</button>".len()..];
    }
    None
}

fn tag_around_id<'a>(html: &'a str, id: &str) -> Option<&'a str> {
    let needle = format!(r#"id="{id}""#);
    let pos = html.find(&needle)?;
    let start = html[..pos].rfind('<')?;
    let end = html[pos..].find('>')? + pos;
    Some(&html[start..=end])
}

#[test]
fn html_contains_required_landmarks_and_live_region() {
    let html = read_asset("index.html");

    assert!(html.contains("<nav"), "missing <nav> landmark");
    assert!(html.contains("<main"), "missing <main> landmark");
    assert!(html.contains("<aside"), "missing <aside> landmark");
    assert!(
        html.contains(r#"aria-live="polite""#),
        "missing aria-live=\"polite\" region"
    );
}

#[test]
fn css_contains_focus_visible_reduced_motion_color_scheme_and_bidi() {
    let css = read_all_styles();

    assert!(
        css.contains(":focus-visible"),
        "missing :focus-visible focus indicator rule"
    );
    assert!(
        css.contains("@media (prefers-reduced-motion: reduce)"),
        "missing @media (prefers-reduced-motion: reduce) rule"
    );
    assert!(
        css.contains("@media (prefers-color-scheme:"),
        "missing @media (prefers-color-scheme: ...) rule"
    );
    assert!(
        css.contains("unicode-bidi: isolate"),
        "missing unicode-bidi: isolate rule for Bidi safety"
    );
}

#[test]
fn html_contains_dir_auto_for_mixed_rtl_ltr_content() {
    let html = read_asset("index.html");
    assert!(
        html.contains(r#"dir="auto""#),
        "missing dir=\"auto\" attribute for mixed RTL/LTR text"
    );
}

#[test]
fn html_contains_rebuilt_state_containers_and_aria_roles() {
    let html = read_asset("index.html");

    for marker in [
        r#"id="empty-state""#,
        r#"id="onboarding-container""#,
        r#"id="notice-stack""#,
        r#"id="timeline-viewport""#,
        r#"role="log""#,
        r#"role="separator""#,
        r#"role="tablist""#,
        r#"role="tab""#,
        r#"role="tabpanel""#,
        r#"role="status""#,
        r#"role="listbox""#,
        r#"aria-live="polite""#,
    ] {
        assert!(
            html.contains(marker),
            "index.html is missing expected accessibility/state marker {marker}"
        );
    }

    for interactive_id in [
        "btn-add-server",
        "btn-open-settings",
        "btn-collapse-sidebar",
        "tab-members",
        "tab-search",
        "tab-thread",
    ] {
        let needle = format!(r#"id="{interactive_id}""#);
        let Some(start) = html.find(&needle) else {
            panic!("index.html is missing expected control {interactive_id}");
        };
        let end = html[start..]
            .find('>')
            .map(|rel| start + rel)
            .unwrap_or(html.len());
        let tag = &html[start..end];
        assert!(
            tag.contains("aria-label=") || tag.contains("aria-controls="),
            "interactive control {interactive_id} lacks accessible labeling"
        );
        assert!(
            tag.contains("type=\"button\""),
            "control {interactive_id} must declare type=\"button\""
        );
    }
}

#[test]
fn icons_js_marks_decorative_svgs_aria_hidden_and_not_focusable() {
    let icons = read_asset("js/icons.js");
    assert!(
        icons.contains(r#"setAttribute("aria-hidden", "true")"#),
        "icons.js must mark decorative SVG icons aria-hidden"
    );
    assert!(
        icons.contains(r#"setAttribute("focusable", "false")"#),
        "icons.js must mark decorative SVG icons non-focusable"
    );
    assert!(
        icons.contains("createElementNS"),
        "icons.js must build SVG nodes via createElementNS (no innerHTML)"
    );
}

#[test]
fn html_exposes_dialog_online_regions_and_controls_contracts() {
    let html = read_asset("index.html");

    for marker in [
        r#"id="settings-view""#,
        r#"id="raw-log-container""#,
        r#"id="live-announcer""#,
        r#"id="autocomplete-popup""#,
        r#"id="typing-indicator""#,
        r#"id="composer-warning""#,
        r#"id="thread-messages""#,
        r#"id="drawer-backdrop""#,
        r#"role="dialog""#,
        r#"aria-modal="true""#,
        r#"aria-haspopup="menu""#,
        r#"aria-haspopup="dialog""#,
        r#"aria-autocomplete="list""#,
        r#"aria-controls="autocomplete-popup""#,
        r#"aria-live="off""#,
        r#"aria-relevant="additions""#,
    ] {
        assert!(
            html.contains(marker),
            "index.html is missing accessibility marker {marker}"
        );
    }

    assert!(
        html.contains(r#"id="timeline-viewport""#) && html.contains(r#"role="log""#),
        "timeline viewport must expose role=log"
    );
    let log_start = html
        .find(r#"id="timeline-viewport""#)
        .expect("timeline viewport present");
    let log_tag_end = html[log_start..].find('>').expect("tag close");
    let log_tag = &html[log_start..log_start + log_tag_end];
    assert!(
        log_tag.contains(r#"aria-live="off""#),
        "timeline role=log must not spam live announcements (aria-live=off)"
    );
    let announcer = tag_around_id(&html, "live-announcer").expect("live announcer tag");
    assert!(
        announcer.contains(r#"aria-live="polite""#) && announcer.contains(r#"aria-atomic="true""#),
        "live announcer must be polite and atomic"
    );
    let notice_stack = tag_around_id(&html, "notice-stack").expect("notice stack tag");
    assert!(
        notice_stack.contains(r#"role="status""#) && notice_stack.contains(r#"aria-live="polite""#),
        "notice stack must be a polite status live region"
    );
    let onboarding = tag_around_id(&html, "onboarding-container").expect("onboarding tag");
    assert!(
        onboarding.contains(r#"role="dialog""#) && onboarding.contains(r#"aria-modal="true""#),
        "onboarding container must be a modal dialog"
    );
}

#[test]
fn html_buttons_with_icons_have_names_and_svgs_are_decorative() {
    let html = read_asset("index.html");
    if let Some(button) = has_svg_button_without_label(&html) {
        panic!("icon-only button lacks aria-label: {button}");
    }
    let mut rest = html.as_str();
    while let Some(pos) = rest.find("<svg") {
        let after = &rest[pos..];
        let Some(end) = after.find('>') else {
            break;
        };
        let tag = &after[..end];
        assert!(
            tag.contains(r#"aria-hidden="true""#),
            "decorative <svg> must be aria-hidden: {tag}"
        );
        assert!(
            tag.contains(r#"focusable="false""#),
            "decorative <svg> must be focusable=false: {tag}"
        );
        rest = &after[end..];
    }
}

#[test]
fn html_dynamic_text_containers_declare_dir_auto() {
    let html = read_asset("index.html");
    for id in [
        "composer-input",
        "thread-composer-input",
        "chat-channel-topic",
        "timeline-items",
        "empty-state-description",
    ] {
        let tag = tag_around_id(&html, id).unwrap_or_else(|| panic!("missing #{id}"));
        assert!(
            tag.contains(r#"dir="auto""#),
            "#{id} must declare dir=\"auto\" for mixed RTL/LTR content: {tag}"
        );
    }
}

#[test]
fn css_covers_new_component_focus_selection_targets_motion_and_reflow() {
    let tokens = read_asset("styles/tokens.css");
    let layout = read_asset("styles/layout.css");
    let components = read_asset("styles/components.css");
    let a11y = read_asset("styles/a11y.css");
    let css = read_all_styles();

    for selector in [
        ".zirc-settings-nav-item:focus-visible",
        ".zirc-toggle:focus-visible",
        ".zirc-raw-log-list:focus-visible",
        ".zirc-quick-switcher input:focus-visible",
        r#".zirc-quick-switcher [role="option"]:focus-visible"#,
        ".zirc-context-menu-item:focus-visible",
        ".zirc-join-tab:focus-visible",
        ".zirc-channel-browser-row:focus-visible",
        ".zirc-autocomplete-item:focus-visible",
        ".zirc-settings-search-result:focus-visible",
        ".zirc-search-result-btn:focus-visible",
    ] {
        assert!(
            css.contains(selector),
            "missing focus-visible rule for {selector}"
        );
    }

    for (selector, label) in [
        (
            r#".zirc-context-tab[aria-selected="true"]"#,
            "context panel tabs",
        ),
        (
            r#".zirc-settings-nav-item[aria-selected="true"]"#,
            "settings nav",
        ),
        (r#".zirc-join-tab[aria-selected="true"]"#, "join tabs"),
        (
            r#".zirc-channel-browser-row[aria-selected="true"]"#,
            "channel browser rows",
        ),
    ] {
        let block = rule_block(&components, &format!("{selector} {{"));
        assert!(!block.is_empty(), "missing selected rule for {label}");
        assert!(
            block.contains("border")
                && (block.contains("background") || block.contains("font-weight")),
            "selected state for {label} must not rely on colour alone: {block}"
        );
    }
    let quick_group = rule_block(&components, r#".zirc-quick-switcher-item:hover,"#);
    assert!(
        quick_group.contains("background-color: var(--zirc-bg-hover)"),
        "quick switcher selected/hover options need a background state"
    );
    assert!(
        components.contains(
            ".zirc-quick-switcher [role=\"option\"][aria-selected=\"true\"] {\n  border-color: var(--zirc-accent);"
        ),
        "quick switcher selected option needs a visible border accent"
    );
    let autocomplete_selected = rule_block(
        &components,
        r#".zirc-autocomplete-item[aria-selected="true"] {"#,
    );
    assert!(
        autocomplete_selected.contains("border-inline-start")
            && autocomplete_selected.contains("font-weight"),
        "autocomplete selected option must not rely on colour alone: {autocomplete_selected}"
    );

    for selector in [".zirc-delivery-retry", ".zirc-toggle", ".zirc-slider"] {
        let block = rule_block(&components, selector);
        assert!(!block.is_empty(), "missing rule for {selector}");
        assert!(
            block.contains("min-block-size: var(--zirc-hit-min)"),
            "{selector} must expose a >=28px hit target: {block}"
        );
    }
    let a11y_targets = rule_block(&a11y, "button,\n[role=\"button\"],");
    assert!(
        a11y_targets.contains("min-inline-size: var(--zirc-hit-min, 28px)")
            && a11y_targets.contains("min-block-size: var(--zirc-hit-min, 28px)"),
        "global target-size rule must enforce >=28px"
    );

    assert!(
        tokens.contains("color-scheme: dark") && tokens.contains("color-scheme: light"),
        "tokens must declare color-scheme for dark and light"
    );
    assert!(
        tokens.contains("@media (prefers-contrast: more)"),
        "tokens must honour prefers-contrast: more"
    );
    assert!(
        components.contains("@media (prefers-reduced-motion: reduce)")
            && layout.contains("@media (prefers-reduced-motion: reduce)"),
        "component and layout animations must be disabled for reduced motion"
    );
    assert!(
        a11y.contains("@media (prefers-reduced-motion: reduce)")
            && a11y.contains("animation-duration: 0.01ms !important")
            && a11y.contains("transition-duration: 0.01ms !important"),
        "global reduced-motion rule must neutralise animations/transitions"
    );

    assert!(
        layout.contains("minmax(0, 1fr)") && layout.contains("min-inline-size: 0"),
        "layout must allow tracks to shrink for 400% reflow"
    );
    assert!(
        layout.contains("@media (max-width: 899px)"),
        "layout must switch to compact rail+main grid below 900px"
    );
    let chat_scroll = rule_block(&layout, ".zirc-chat-scroll");
    assert!(
        chat_scroll.contains("overflow-x: hidden"),
        "timeline must not create horizontal scrollbars at high zoom"
    );
    let settings_content = rule_block(&components, ".zirc-settings-content");
    assert!(
        settings_content.contains("min-inline-size: 0")
            && settings_content.contains("overflow-y: auto"),
        "settings panel must shrink and scroll vertically"
    );
    let raw_log_text = rule_block(&components, ".zirc-raw-log-text");
    assert!(
        raw_log_text.contains("overflow-wrap: anywhere"),
        "raw log text must wrap instead of overflowing"
    );
    for selector in [
        ".zirc-network-modal",
        ".zirc-settings",
        ".zirc-raw-log",
        ".zirc-quick-switcher",
    ] {
        let block = rule_block(&components, &format!("{selector} {{"));
        assert!(
            block.contains("inline-size: min("),
            "{selector} must constrain width to the viewport: {block}"
        );
    }
}

#[test]
fn css_does_not_hardcode_colors_outside_tokens() {
    for rel in [
        "styles/layout.css",
        "styles/components.css",
        "styles/a11y.css",
    ] {
        let css = strip_css_comments(&read_asset(rel));
        for line in css.lines() {
            assert!(
                !line.contains("rgb(") && !line.contains("rgba(") && !line.contains("hsl("),
                "{rel} must use tokens instead of hardcoded colours: {line}"
            );
            let bytes: Vec<char> = line.chars().collect();
            for (idx, ch) in bytes.iter().enumerate() {
                if *ch != '#' {
                    continue;
                }
                let hex_len = bytes[idx + 1..]
                    .iter()
                    .take_while(|c| c.is_ascii_hexdigit())
                    .count();
                assert!(
                    !matches!(hex_len, 3 | 4 | 6 | 8),
                    "{rel} must use tokens instead of hardcoded hex colour: {line}"
                );
            }
        }
    }
}

#[test]
fn js_overlays_trap_focus_close_on_escape_and_restore_focus() {
    let expected: &[(&str, &[&str])] = &[
        (
            "js/network-modal.js",
            &[
                r#"role: "dialog""#,
                r#""aria-modal": "true""#,
                r#"event.key === "Escape""#,
                r#"event.key === "Tab""#,
                "focusInHandler",
                "previousFocus",
            ],
        ),
        (
            "js/join-modal.js",
            &[
                r#"role: "dialog""#,
                r#""aria-modal": "true""#,
                r#"event.key === "Escape""#,
                r#"event.key === "Tab""#,
                "focusInHandler",
                "previousFocus",
            ],
        ),
        (
            "js/settings.js",
            &[
                r#"shell.setAttribute("role", "dialog")"#,
                r#"shell.setAttribute("aria-modal", "true")"#,
                r#"ev.key === "Escape""#,
                r#"ev.key === "Tab""#,
                "handleDocumentFocusIn",
                "hasHigherModalOpen",
            ],
        ),
        (
            "js/raw-log.js",
            &[
                r#"modal.setAttribute("role", "dialog")"#,
                r#"modal.setAttribute("aria-modal", "true")"#,
                r#"event.key === "Escape""#,
                r#"event.key === "Tab""#,
                "focusInHandler",
                "state.trigger",
            ],
        ),
        (
            "js/onboarding.js",
            &[
                r#"key === "Escape""#,
                r#"key !== "Tab""#,
                "focusInHandler",
                "safeFocus(card)",
            ],
        ),
        (
            "js/shortcuts.js",
            &[
                r#"modal.setAttribute("role", "dialog")"#,
                r#"modal.setAttribute("aria-modal", "true")"#,
                r#"ev.key === "Escape""#,
                r#"ev.key === "Tab""#,
                "lastFocusedElement",
                "getFocusable",
            ],
        ),
        (
            "js/layout.js",
            &[
                "function trapFocus",
                "setNodeInert",
                r#"setAttribute("aria-modal", "true")"#,
                "handleLayoutEscape",
                "focusContextTrigger",
            ],
        ),
        (
            "js/context-menu.js",
            &[
                r#"menu.setAttribute("role", "menu")"#,
                r#"button.setAttribute("role", "menuitem")"#,
                r#"key === "Escape""#,
                r#"key === "Tab""#,
                "focusTarget.focus()",
            ],
        ),
        (
            "js/app.js",
            &[
                r#"pop.setAttribute("role", "dialog")"#,
                r#"event.key === "Escape""#,
                r#"event.key !== "Tab""#,
                "helpPopoverFocusables",
                "closeHelpPopover(true)",
            ],
        ),
    ];

    for (rel, needles) in expected {
        let source = read_asset(rel);
        for needle in *needles {
            assert!(
                source.contains(needle),
                "{rel} is missing expected focus-trap/ARIA pattern {needle:?}"
            );
        }
    }
}

#[test]
fn js_lists_live_regions_and_aria_contracts_are_present() {
    for (rel, needles) in [
        (
            "js/composer.js",
            &["aria-activedescendant", "aria-selected", "role", "option"][..],
        ),
        (
            "js/shortcuts.js",
            &[
                "aria-activedescendant",
                "aria-selected",
                "aria-controls",
                "role",
                "combobox",
                "option",
            ][..],
        ),
        (
            "js/join-modal.js",
            &[
                "aria-activedescendant",
                "aria-selected",
                "tablist",
                "tabpanel",
                "listbox",
                "option",
                "role",
            ][..],
        ),
        (
            "js/context-menu.js",
            &[
                "separator",
                "aria-disabled",
                "aria-haspopup",
                "aria-expanded",
            ][..],
        ),
        (
            "js/raw-log.js",
            &[
                r#"setAttribute("role", "log")"#,
                "aria-live",
                "polite",
                "dir",
                "ltr",
            ][..],
        ),
        (
            "js/settings.js",
            &[
                "role",
                "alert",
                "status",
                "aria-selected",
                "aria-checked",
                "aria-invalid",
            ][..],
        ),
        (
            "js/onboarding.js",
            &["role", "alert", "aria-live", "assertive"][..],
        ),
        (
            "js/network-modal.js",
            &[
                "role",
                "alert",
                "aria-invalid",
                "aria-describedby",
                "aria-pressed",
            ][..],
        ),
        (
            "js/chat.js",
            &["role", "status", "aria-label", "aria-hidden"][..],
        ),
    ] {
        let source = read_asset(rel);
        for needle in needles {
            assert!(
                source.contains(needle),
                "{rel} is missing expected ARIA contract token {needle:?}"
            );
        }
    }
    assert!(read_asset("js/context-menu.js").contains(r#""role", "menu""#));
    let app = read_asset("js/app.js");
    assert!(
        app.contains("setAttribute(\"aria-haspopup\", \"dialog\")")
            && app.contains("aria-expanded"),
        "topic popover trigger must expose dialog semantics"
    );
}

#[test]
fn js_bidi_isolation_and_icon_hiding_are_applied() {
    let chat = read_asset("js/chat.js");
    let layout = read_asset("js/layout.js");
    let raw_log = read_asset("js/raw-log.js");
    let composer_css = read_asset("styles/components.css");
    assert!(
        chat.contains(r#"setAttribute("dir", "auto")"#),
        "chat.js must set dir=auto on message content/authors"
    );
    assert!(
        layout.contains(r#"setAttribute("dir", "auto")"#),
        "layout.js must set dir=auto on search/thread text"
    );
    assert!(
        raw_log.contains(r#"setAttribute("dir", "ltr")"#),
        "raw-log.js must force LTR for protocol lines"
    );
    assert!(
        composer_css.contains("unicode-bidi: isolate")
            && composer_css.contains("unicode-bidi: plaintext"),
        "CSS must isolate nicks and use plaintext bidi for raw log lines"
    );
}

#[test]
fn shortcuts_js_declares_all_default_keyboard_bindings() {
    let source = read_asset("js/shortcuts.js");
    let expected = [
        ("quick_switch", "Ctrl+K"),
        ("search", "Ctrl+F"),
        ("toggle_sidebar", "Ctrl+B"),
        ("toggle_context", "Ctrl+U"),
        ("prev_channel", "Alt+ArrowUp"),
        ("next_channel", "Alt+ArrowDown"),
        ("prev_unread", "Alt+Shift+ArrowUp"),
        ("next_unread", "Alt+Shift+ArrowDown"),
        ("select_network", "Alt+1..9"),
        ("zoom_in", "Ctrl++"),
        ("zoom_out", "Ctrl+-"),
        ("zoom_reset", "Ctrl+0"),
        ("mark_all_read", "Shift+Escape"),
        ("open_settings", "Ctrl+,"),
        ("help", "Ctrl+/"),
        ("escape", "Escape"),
        ("jump_bottom", "End"),
        ("page_up", "PageUp"),
        ("page_down", "PageDown"),
        ("tab_next", "Tab"),
        ("tab_prev", "Shift+Tab"),
        ("composer_send", "Enter"),
        ("composer_newline", "Shift+Enter"),
        ("composer_history_prev", "ArrowUp"),
        ("composer_history_next", "ArrowDown"),
        ("composer_complete", "Tab"),
        ("composer_escape", "Escape"),
        ("modal_escape", "Escape"),
        ("modal_tab_next", "Tab"),
        ("modal_tab_prev", "Shift+Tab"),
    ];
    assert_eq!(expected.len(), 30, "keyboard map contract has 30 entries");
    for (id, keys) in expected {
        let needle = format!(r#"id: "{id}""#);
        let Some(pos) = source.find(&needle) else {
            panic!("shortcuts.js is missing default binding id {id}");
        };
        let end = (pos + 260).min(source.len());
        let window = &source[pos..end];
        assert!(
            window.contains(&format!(r#"defaultKeys: "{keys}""#)),
            "shortcut {id} must default to {keys}"
        );
        let label_case = format!(r#"case "{id}":"#);
        assert!(
            source.contains(&label_case),
            "shortcut {id} is missing its localized label case"
        );
    }
}
