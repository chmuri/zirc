//! Safe custom emoji pack snapshot/resolver contract tests.

use irc_core::{CustomEmojiEntrySnapshot, CustomEmojiPackSnapshot, Event, EventBatch};
use irc_ui::json_codec::encode_event_batch;

#[test]
fn custom_pack_snapshot_contains_no_paths_or_bytes() {
    let packs = vec![CustomEmojiPackSnapshot {
        id: "opaque-pack".to_owned(),
        name: "Party".to_owned(),
        nsfw: false,
        entries: vec![CustomEmojiEntrySnapshot {
            id: "opaque-emote".to_owned(),
            alias: "party_cat".to_owned(),
            label: "party cat".to_owned(),
            mime: "image/png".to_owned(),
            nsfw: false,
        }],
    }];
    let json = encode_event_batch(&EventBatch {
        events: vec![Event::CustomEmojiPacksSnapshot { packs }],
    });
    assert!(json.contains("custom_emoji_packs_snapshot"));
    assert!(json.contains("party_cat"));
    assert!(!json.contains("/home/"));
    assert!(!json.contains("base64"));
}

#[test]
fn custom_pack_limits_are_bounded_by_encoder() {
    let mut entries = Vec::new();
    for i in 0..300 {
        entries.push(CustomEmojiEntrySnapshot {
            id: format!("e-{i}"),
            alias: format!("alias{i}"),
            label: format!("Alias {i}"),
            mime: "image/png".to_owned(),
            nsfw: false,
        });
    }
    let mut packs = Vec::new();
    for i in 0..20 {
        packs.push(CustomEmojiPackSnapshot {
            id: format!("p-{i}"),
            name: format!("Pack {i}"),
            nsfw: false,
            entries: entries.clone(),
        });
    }
    let json = encode_event_batch(&EventBatch {
        events: vec![Event::CustomEmojiPacksSnapshot { packs }],
    });
    assert!(json.matches("\"alias299\"").count() <= 16);
}
