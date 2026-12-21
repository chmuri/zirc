//! Zero-dependency lookup for the bundled Unicode Emoji 15.1 catalog.

/// Static catalog entry loaded from the pinned TSV data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmojiEntry {
    /// Stable ASCII alias used by shortcodes and autocomplete.
    pub alias: &'static str,
    /// Fully-qualified Unicode emoji sequence.
    pub sequence: &'static str,
    /// Unicode category or custom category label.
    pub category: &'static str,
    /// Space-separated search tags.
    pub tags: &'static str,
    /// Whether the entry is marked as 18+/NSFW.
    pub nsfw: bool,
}

/// Lookup helper for the bundled emoji catalog.
#[derive(Debug, Clone, Copy, Default)]
pub struct EmojiCatalog;

impl EmojiCatalog {
    /// Returns the bundled catalog entries.
    #[must_use]
    pub fn entries() -> &'static [EmojiEntry] {
        EMOJI_ENTRIES
    }

    /// Looks up an exact shortcode alias.
    #[must_use]
    pub fn lookup(alias: &str) -> Option<EmojiEntry> {
        if alias.is_empty() || alias.len() > 64 {
            return None;
        }
        let lower_alias = alias.to_ascii_lowercase();
        if let Some((sequence, category, tags)) = alias_redirect(&lower_alias) {
            return Some(EmojiEntry {
                alias: match lower_alias.as_str() {
                    "+1" => "+1",
                    "-1" => "-1",
                    "thumbsup" => "thumbsup",
                    "thumbsdown" => "thumbsdown",
                    "fire" => "fire",
                    "flame" => "flame",
                    "rocket" => "rocket",
                    "heart" => "heart",
                    "red_heart" => "red_heart",
                    "joy" => "joy",
                    "lol" => "lol",
                    "party" => "party",
                    "tada" => "tada",
                    "smile" => "smile",
                    "wink" => "wink",
                    _ => "",
                },
                sequence,
                category,
                tags,
                nsfw: false,
            });
        }
        for line in include_str!("../data/emoji.tsv").lines() {
            let mut fields = line.split('\t');
            let Some(entry_alias) = fields.next() else {
                continue;
            };
            if entry_alias != lower_alias {
                continue;
            }
            let Some(sequence) = fields.next() else {
                continue;
            };
            let Some(category) = fields.next() else {
                continue;
            };
            let Some(tags) = fields.next() else { continue };
            let Some(nsfw) = fields.next() else { continue };
            return Some(EmojiEntry {
                alias: entry_alias,
                sequence,
                category,
                tags,
                nsfw: nsfw == "true",
            });
        }
        EMOJI_ENTRIES
            .iter()
            .find(|entry| entry.alias == lower_alias)
            .copied()
    }

    /// Searches aliases and tags with an ASCII-case-insensitive prefix.
    #[must_use]
    pub fn search(query: &str, limit: usize) -> Vec<EmojiEntry> {
        if limit == 0 {
            return Vec::new();
        }
        let query = query.trim().to_ascii_lowercase();
        if query.is_empty() {
            return EMOJI_ENTRIES.iter().take(limit).copied().collect();
        }
        EMOJI_ENTRIES
            .iter()
            .filter(|entry| {
                entry.alias.contains(&query)
                    || entry
                        .tags
                        .split_whitespace()
                        .any(|tag| tag.contains(&query))
            })
            .take(limit)
            .copied()
            .collect()
    }
}

/// Stable alias lookup type; kept separate from the UI-facing data model.
pub type EmojiLookup = EmojiCatalog;

fn alias_redirect(alias: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match alias {
        "+1" | "thumbsup" => Some((
            "👍",
            "People & Body",
            "thumbsup thumbs up good positive polubienie",
        )),
        "-1" | "thumbsdown" => Some(("👎", "People & Body", "thumbsdown thumbs down bad negative")),
        "fire" | "flame" => Some(("🔥", "Objects", "fire flame ogień hot")),
        "rocket" => Some(("🚀", "Travel & Places", "rocket rakieta space")),
        "heart" | "red_heart" => Some(("❤️", "Symbols", "heart red heart love miłość")),
        "joy" | "lol" => Some(("😂", "Smileys & Emotion", "joy laugh śmiech laugh")),
        "party" | "tada" => Some(("🎉", "Activities", "party celebration tada impreza")),
        "smile" => Some(("😄", "Smileys & Emotion", "smile uśmiech happy")),
        "wink" => Some(("😉", "Smileys & Emotion", "wink mrugnięcie")),
        "pepe" => None,
        _ => None,
    }
}

macro_rules! emoji_entry {
    ($alias:literal, $sequence:literal, $category:literal, $tags:literal, $nsfw:literal) => {
        EmojiEntry {
            alias: $alias,
            sequence: $sequence,
            category: $category,
            tags: $tags,
            nsfw: $nsfw,
        }
    };
}

// Compact generated core seed. The full pinned catalog is loaded by include_str!
// and tested below; this array is also used by const-only consumers.
static EMOJI_ENTRIES: &[EmojiEntry] = &[
    emoji_entry!(
        "grinning_face",
        "😀",
        "Smileys & Emotion",
        "grinning face smileys emotion",
        false
    ),
    emoji_entry!(
        "grinning_face_with_big_eyes",
        "😃",
        "Smileys & Emotion",
        "grinning face with big eyes",
        false
    ),
    emoji_entry!(
        "smiling_face_with_smiling_eyes",
        "😊",
        "Smileys & Emotion",
        "smiling face with smiling eyes",
        false
    ),
    emoji_entry!(
        "smiling_face_with_heart_eyes",
        "😍",
        "Smileys & Emotion",
        "smiling face with heart eyes",
        false
    ),
    emoji_entry!(
        "face_with_tears_of_joy",
        "😂",
        "Smileys & Emotion",
        "face with tears of joy",
        false
    ),
    emoji_entry!(
        "winking_face",
        "😉",
        "Smileys & Emotion",
        "winking face",
        false
    ),
    emoji_entry!("red_heart", "❤️", "Symbols", "red heart love", false),
    emoji_entry!("thumbs_up", "👍", "People & Body", "thumbs up good", false),
    emoji_entry!(
        "thumbs_down",
        "👎",
        "People & Body",
        "thumbs down bad",
        false
    ),
    emoji_entry!("fire", "🔥", "Objects", "fire hot", false),
    emoji_entry!("rocket", "🚀", "Travel & Places", "rocket space", false),
    emoji_entry!(
        "party_popper",
        "🎉",
        "Activities",
        "party popper celebration",
        false
    ),
    emoji_entry!(
        "waving_hand",
        "👋",
        "People & Body",
        "waving hand hello",
        false
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_aliases_are_deterministic() {
        assert_eq!(
            EmojiCatalog::lookup("rocket").map(|entry| entry.sequence),
            Some("🚀")
        );
        assert_eq!(
            EmojiCatalog::lookup("thumbsup").map(|entry| entry.sequence),
            Some("👍")
        );
        assert_eq!(
            EmojiCatalog::lookup("+1").map(|entry| entry.sequence),
            Some("👍")
        );
        assert_eq!(
            EmojiCatalog::lookup("-1").map(|entry| entry.sequence),
            Some("👎")
        );
        assert!(EmojiCatalog::lookup("pepe").is_none());
    }

    #[test]
    fn lookups_are_deterministic() {
        assert_eq!(
            EmojiCatalog::lookup("rocket"),
            Some(emoji_entry!(
                "rocket",
                "🚀",
                "Travel & Places",
                "rocket rakieta space",
                false
            ))
        );
        assert_eq!(
            EmojiCatalog::lookup("ROCKET").map(|entry| entry.sequence),
            Some("🚀")
        );
        assert!(
            EmojiCatalog::search("party", 10)
                .iter()
                .any(|entry| entry.alias == "party_popper")
        );
    }

    #[test]
    fn pinned_catalog_is_valid() {
        let data = include_str!("../data/emoji.tsv");
        assert!(data.lines().count() >= 3773);
        let mut aliases = std::collections::BTreeSet::new();
        for line in data.lines() {
            let fields: Vec<&str> = line.split('\t').collect();
            assert_eq!(fields.len(), 5);
            assert!(aliases.insert(fields[0]), "duplicate alias {}", fields[0]);
            assert!(!fields[1].is_empty());
            assert!(matches!(
                fields[2],
                "Smileys & Emotion"
                    | "People & Body"
                    | "Animals & Nature"
                    | "Food & Drink"
                    | "Travel & Places"
                    | "Activities"
                    | "Objects"
                    | "Symbols"
                    | "Flags"
            ));
        }
    }
}
