//! Offline tests for bounded local emoji pack loading.

use irc_store::{EmojiPackError, StorePaths, load_emoji_packs};

fn temp_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("zirc-{name}-{}", std::process::id()))
}

#[test]
fn missing_pack_directory_returns_read_error() {
    let temp = temp_dir("no-packs");
    let _ = std::fs::remove_dir_all(&temp);
    let paths = StorePaths::from_base_dir(&temp);
    assert_eq!(load_emoji_packs(&paths), Err(EmojiPackError::ReadFailed));
}

#[test]
fn loads_valid_png_pack_and_rejects_unknown_mime() {
    let temp = temp_dir("valid-pack");
    let _ = std::fs::remove_dir_all(&temp);
    let pack_dir = temp.join("data/emoji-packs/custom");
    std::fs::create_dir_all(&pack_dir).expect("create pack dir");
    std::fs::write(
        pack_dir.join("manifest.json"),
        r#"{"id":"custom","name":"Custom","nsfw":false,"emotes":[{"alias":"party_cat","file":"party.png","nsfw":false}]}"#,
    ).expect("write manifest");
    std::fs::write(
        pack_dir.join("party.png"),
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a],
    )
    .expect("write png");

    let paths = StorePaths::from_base_dir(&temp);
    let packs = load_emoji_packs(&paths).expect("load pack");
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].emotes.len(), 1);
    assert_eq!(packs[0].emotes[0].alias, "party_cat");

    std::fs::write(pack_dir.join("party.png"), b"not-an-image").expect("replace png");
    assert_eq!(
        load_emoji_packs(&paths),
        Err(EmojiPackError::UnsafeSignature)
    );
    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn rejects_traversal_and_active_svg() {
    let temp = temp_dir("unsafe-pack");
    let _ = std::fs::remove_dir_all(&temp);
    let pack_dir = temp.join("data/emoji-packs/unsafe");
    std::fs::create_dir_all(&pack_dir).expect("create pack dir");
    std::fs::write(
        pack_dir.join("manifest.json"),
        r#"{"id":"unsafe","name":"Unsafe","nsfw":false,"emotes":[{"alias":"evil","file":"evil.svg","nsfw":false}]}"#,
    ).expect("write manifest");
    std::fs::write(
        pack_dir.join("evil.svg"),
        br#"<svg><script>alert(1)</script></svg>"#,
    )
    .expect("write svg");

    let paths = StorePaths::from_base_dir(&temp);
    assert_eq!(load_emoji_packs(&paths), Err(EmojiPackError::UnsafeSvg));

    std::fs::write(
        pack_dir.join("manifest.json"),
        r#"{"id":"unsafe","name":"Unsafe","nsfw":false,"emotes":[{"alias":"evil","file":"../outside.svg","nsfw":false}]}"#,
    ).expect("rewrite manifest");
    assert_eq!(
        load_emoji_packs(&paths),
        Err(EmojiPackError::InvalidFileName)
    );
    let _ = std::fs::remove_dir_all(&temp);
}
