//! Offline tests for persisted UI state (`state_dir/ui-state.conf`).

#![forbid(unsafe_code)]
#![allow(clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use irc_store::{
    MAX_DRAFT_BYTES, MAX_DRAFTS, UI_STATE_SCHEMA_VERSION, UiState, WindowGeometry, load_ui_state,
    normalize_ui_state, parse_ui_state, save_ui_state, serialize_ui_state,
};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "zirc_ui_state_{tag}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

fn sample_state() -> UiState {
    let mut drafts = BTreeMap::new();
    drafts.insert(
        "1:42".to_owned(),
        "hello \"world\"\nline 2\t#tag".to_owned(),
    );
    drafts.insert("2:9".to_owned(), "zażółć gęślą jaźń 🚀".to_owned());
    UiState {
        schema_version: UI_STATE_SCHEMA_VERSION,
        window: WindowGeometry {
            width: 1366,
            height: 768,
            x: Some(-120),
            y: Some(48),
            maximized: Some(false),
        },
        sidebar_width: Some(260),
        context_width: Some(300),
        sidebar_collapsed: Some(true),
        context_collapsed: Some(false),
        collapsed_sections: vec!["channels".to_owned(), "dms".to_owned()],
        rail_order: vec!["libera".to_owned(), "oftc".to_owned()],
        last_channel: Some((1, 42)),
        drafts,
        density: Some("compact".to_owned()),
        theme: Some("slate".to_owned()),
        emoji_recent: Vec::new(),
        emoji_favorites: Vec::new(),
    }
}

#[test]
fn missing_file_returns_defaults_without_warning() {
    let dir = temp_dir("missing");
    let path = dir.join("ui-state.conf");
    let loaded = load_ui_state(&path);
    assert_eq!(loaded.state, UiState::default());
    assert!(loaded.warning.is_none());
    assert!(!loaded.corrupt);
}

#[test]
fn save_and_load_round_trip_preserves_all_fields() {
    let dir = temp_dir("roundtrip");
    let path = dir.join("nested").join("ui-state.conf");
    let original = sample_state();
    save_ui_state(&path, &original).expect("save should succeed");

    let text = fs::read_to_string(&path).expect("state file");
    assert!(text.contains("schema_version = 1"));
    assert!(text.contains("[window]"));
    assert!(text.contains("[panels]"));
    assert!(text.contains("[sections]"));
    assert!(text.contains("[rail]"));
    assert!(text.contains("[last_channel]"));
    assert!(text.contains("[drafts]"));
    assert!(text.contains("\\n"));
    assert!(text.contains("\\\""));
    assert!(text.contains("\\t"));

    let loaded = load_ui_state(&path);
    assert!(loaded.warning.is_none(), "{:?}", loaded.warning);
    assert!(!loaded.corrupt);
    assert_eq!(loaded.state, original);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "UI state may contain private drafts");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn serialize_parse_round_trip_matches_save_load() {
    let original = sample_state();
    let text = serialize_ui_state(&original);
    let (parsed, warnings) = parse_ui_state(&text).expect("serialized state parses");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(parsed, original);
}

#[test]
fn migration_fills_defaults_for_missing_and_older_fields() {
    let legacy = r#"
[window]
width = 900
height = 600

[drafts]
1:7 = "old draft"
"#;
    let (state, warnings) = parse_ui_state(legacy).expect("legacy state should parse");
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(state.schema_version, UI_STATE_SCHEMA_VERSION);
    assert_eq!(state.window.width, 900);
    assert_eq!(state.window.height, 600);
    assert_eq!(state.window.x, None);
    assert_eq!(state.sidebar_width, None);
    assert_eq!(state.collapsed_sections, Vec::<String>::new());
    assert_eq!(state.last_channel, None);
    assert_eq!(
        state.drafts.get("1:7").map(String::as_str),
        Some("old draft")
    );

    let future = "[state]\nschema_version = 99\n[window]\nwidth = 1000\nheight = 700\n";
    let (state, warnings) = parse_ui_state(future).expect("future state should parse");
    assert_eq!(state.schema_version, 99);
    assert!(warnings.iter().any(|w| w.contains("newer")));
    assert_eq!(state.window.width, 1000);
}

#[test]
fn unknown_sections_and_keys_are_ignored_with_warning() {
    let text = r#"
[state]
schema_version = 1
future_key = 42

[window]
width = 1024
height = 768
dpi_mode = "experimental"

[unknown]
foo = "bar"

[panels]
sidebar_width = 250
"#;
    let loaded_text = parse_ui_state(text).expect("unknown entries are non-fatal");
    let (state, warnings) = loaded_text;
    assert_eq!(state.window.width, 1024);
    assert_eq!(state.sidebar_width, Some(250));
    assert_eq!(warnings.len(), 4, "{warnings:?}");
}

#[test]
fn corrupt_state_falls_back_to_defaults_with_warning_and_backup() {
    let dir = temp_dir("corrupt");
    let path = dir.join("ui-state.conf");
    fs::create_dir_all(&dir).expect("mkdir");
    let broken = "[window]\nwidth = not-a-number\n[unterminated\n";
    fs::write(&path, broken).expect("write corrupt state");

    let loaded = load_ui_state(&path);
    assert!(loaded.corrupt);
    assert_eq!(loaded.state, UiState::default());
    let warning = loaded.warning.expect("warning expected");
    assert!(warning.contains("line"), "{warning}");

    let backup = dir.join("ui-state.conf.bak");
    assert!(backup.exists(), "corrupt file must be backed up");
    assert_eq!(fs::read_to_string(&backup).expect("backup"), broken);
    assert_eq!(
        fs::read_to_string(&path).expect("original still untouched"),
        broken
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&backup)
            .expect("backup metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Existing backup is not overwritten by a second corrupt load.
    fs::write(&path, "[still broken\n").expect("write second corrupt");
    let second = load_ui_state(&path);
    assert!(second.corrupt);
    assert_eq!(fs::read_to_string(&backup).expect("backup"), broken);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn truncated_and_oversized_files_fall_back_safely() {
    let dir = temp_dir("truncated");
    let path = dir.join("ui-state.conf");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(&path, "[drafts]\n1:2 = \"unterminated").expect("write truncated");
    let loaded = load_ui_state(&path);
    assert!(loaded.corrupt);
    assert!(loaded.warning.is_some());
    assert_eq!(loaded.state, UiState::default());

    let oversized_path = dir.join("oversized.conf");
    fs::write(
        &oversized_path,
        "x".repeat(irc_store::MAX_UI_STATE_FILE_BYTES + 1),
    )
    .expect("write oversized");
    let oversized = load_ui_state(&oversized_path);
    assert!(oversized.corrupt);
    assert!(oversized.warning.is_some());
    assert_eq!(oversized.state, UiState::default());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn partial_last_channel_is_ignored_with_warning() {
    let text = "[last_channel]\nserver_id = 2\n";
    let (state, warnings) = parse_ui_state(text).expect("partial last channel should parse");
    assert_eq!(state.last_channel, None);
    assert!(warnings.iter().any(|w| w.contains("incomplete")));
}

#[test]
fn sensitive_drafts_are_dropped_on_save_and_load_but_chat_is_kept() {
    let mut state = UiState::default();
    state
        .drafts
        .insert("1:1".to_owned(), "/raw PASS hunter2".to_owned());
    state
        .drafts
        .insert("1:2".to_owned(), "/quote AUTHENTICATE abc".to_owned());
    state
        .drafts
        .insert("1:3".to_owned(), "/join #secret channel-key".to_owned());
    state
        .drafts
        .insert("1:4".to_owned(), "/msg NickServ IDENTIFY secret".to_owned());
    state
        .drafts
        .insert("1:5".to_owned(), "pass the salt, please".to_owned());
    state
        .drafts
        .insert("bad key".to_owned(), "kept?".to_owned());

    let normalized = normalize_ui_state(&state);
    assert_eq!(normalized.drafts.len(), 1);
    assert_eq!(
        normalized.drafts.get("1:5").map(String::as_str),
        Some("pass the salt, please")
    );

    // Hand-crafted file with a sensitive draft is also filtered on load.
    let crafted =
        "[state]\nschema_version = 1\n[drafts]\n1:1 = \"/raw PASS secret\"\n1:2 = \"normal\"\n";
    let (loaded, _) = parse_ui_state(crafted).expect("crafted state parses");
    assert_eq!(loaded.drafts.len(), 1);
    assert_eq!(loaded.drafts.get("1:2").map(String::as_str), Some("normal"));
    assert!(!serialize_ui_state(&state).contains("hunter2"));
}

#[test]
fn draft_length_and_count_caps_are_enforced() {
    let mut state = UiState::default();
    let long_utf8 = "ż".repeat(500); // 1000 bytes
    state.drafts.insert("1:1".to_owned(), long_utf8);
    for index in 0..(MAX_DRAFTS as u64 + 10) {
        state
            .drafts
            .insert(format!("1:{}", index + 10), "short".to_owned());
    }
    let normalized = normalize_ui_state(&state);
    assert_eq!(normalized.drafts.len(), MAX_DRAFTS);
    let first = normalized
        .drafts
        .get("1:1")
        .expect("long draft should be truncated, not dropped");
    assert!(first.len() <= MAX_DRAFT_BYTES);
    assert_eq!(first.len() % 2, 0, "UTF-8 boundary preserved");
}

#[test]
fn save_normalizes_window_geometry_and_strips_control_chars() {
    let dir = temp_dir("normalize");
    let path = dir.join("ui-state.conf");
    let state = UiState {
        window: WindowGeometry {
            width: 10,
            height: 99_999,
            x: Some(-99_999),
            y: Some(99_999),
            maximized: Some(true),
        },
        ..UiState::default()
    };
    let mut state = state;
    state
        .drafts
        .insert("1:1".to_owned(), "a\u{0007}b\r\nc".to_owned());
    save_ui_state(&path, &state).expect("save");
    let loaded = load_ui_state(&path).state;
    assert_eq!(loaded.window.width, irc_store::MIN_WINDOW_WIDTH);
    assert_eq!(loaded.window.height, irc_store::MAX_WINDOW_DIMENSION);
    assert_eq!(loaded.window.x, Some(-irc_store::MAX_WINDOW_POSITION));
    assert_eq!(loaded.window.y, Some(irc_store::MAX_WINDOW_POSITION));
    assert_eq!(loaded.window.maximized, Some(true));
    assert_eq!(loaded.drafts.get("1:1").map(String::as_str), Some("ab\nc"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn atomic_save_leaves_no_temp_files_and_ignores_stale_temp() {
    let dir = temp_dir("atomic");
    let path = dir.join("ui-state.conf");
    fs::create_dir_all(&dir).expect("mkdir");
    fs::write(dir.join(".ui-state.conf.999.0.tmp"), b"partial junk").expect("write tmp");

    save_ui_state(&path, &sample_state()).expect("first save");
    save_ui_state(&path, &UiState::default()).expect("second save");
    let mut names: Vec<String> = fs::read_dir(&dir)
        .expect("read dir")
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    // Only the stale temp written by the test and the final state file remain.
    assert_eq!(
        names,
        vec![
            ".ui-state.conf.999.0.tmp".to_owned(),
            "ui-state.conf".to_owned()
        ]
    );
    let loaded = load_ui_state(&path);
    assert!(loaded.warning.is_none(), "{:?}", loaded.warning);
    assert_eq!(loaded.state, UiState::default());
    let _ = fs::remove_dir_all(&dir);
}
