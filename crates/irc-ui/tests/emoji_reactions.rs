//! Static accessibility and IPC contract tests for emoji reactions.

#[test]
fn reaction_ui_contract_is_present() {
    let chat = include_str!("../assets/js/chat.js");
    let emoji = include_str!("../assets/js/emoji.js");
    assert!(chat.contains("zirc-reaction"));
    assert!(chat.contains("aria-pressed"));
    assert!(chat.contains("chat.reaction_add"));
    assert!(emoji.contains("openReactionPicker"));
    assert!(emoji.contains("ToggleReaction"));
    assert!(!emoji.contains("innerHTML"));
}
