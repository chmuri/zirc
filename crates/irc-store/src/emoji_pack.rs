//! Local custom emoji pack manifest validation and bounded loading.

use std::fmt;
use std::fs;
use std::path::PathBuf;

pub const MAX_PACK_MANIFEST_BYTES: usize = 256 * 1024;
pub const MAX_PACKS: usize = 16;
pub const MAX_EMOTES_PER_PACK: usize = 256;
pub const MAX_EMOTE_BYTES: usize = 512 * 1024;
pub const MAX_PACK_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmojiPackEmote {
    pub alias: String,
    pub file: String,
    pub tags: Vec<String>,
    pub nsfw: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmojiPack {
    pub id: String,
    pub name: String,
    pub nsfw: bool,
    pub emotes: Vec<EmojiPackEmote>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmojiPackError {
    ManifestTooLarge,
    TooManyPacks,
    TooManyEmotes,
    InvalidJson,
    InvalidAlias,
    InvalidFileName,
    InvalidPackId,
    SymlinkRejected,
    PathTraversalRejected,
    AssetTooLarge,
    UnsafeSignature,
    UnsafeSvg,
    ReadFailed,
}

impl fmt::Display for EmojiPackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for EmojiPackError {}

fn valid_alias(alias: &str) -> bool {
    (2..=32).contains(&alias.len())
        && alias.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'+')
        })
}

fn valid_pack_id(id: &str) -> bool {
    (2..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn json_string_field(input: &str, field: &str) -> Option<String> {
    let key = format!("\"{field}\"");
    let mut rest = input.split_once(&key)?.1.trim_start();
    rest = rest.strip_prefix(':')?.trim_start();
    rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => {
                let escaped = chars.next()?;
                match escaped {
                    '"' | '\\' | '/' => out.push(escaped),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    _ => return None,
                }
            }
            ch if ch.is_control() => return None,
            ch => out.push(ch),
        }
    }
    None
}

fn extract_object(raw: &str) -> Option<Vec<String>> {
    let mut objects = Vec::new();
    let mut depth = 0usize;
    let mut start = None;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in raw.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(idx);
                }
                depth = depth.saturating_add(1);
            }
            '}' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    if let Some(begin) = start {
                        objects.push(raw[begin..=idx].to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    if depth == 0 { Some(objects) } else { None }
}

fn manifest_emote_objects(raw: &str) -> Option<Vec<String>> {
    let emotes_marker = raw.find("\"emotes\"")?;
    let array = raw[emotes_marker..].split_once(':')?.1.trim_start();
    let array = array.strip_prefix('[')?.trim_start();
    let end = array.find(']').unwrap_or(array.len());
    extract_object(&array[..end])
}

fn safe_asset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

fn is_safe_svg(bytes: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    !lower.contains("<script")
        && !lower.contains("<foreignobject")
        && !lower.contains(" on")
        && !lower.contains("javascript:")
        && !lower.contains("data:")
        && !lower.contains("http://")
        && !lower.contains("https://")
}

fn validate_asset(bytes: &[u8]) -> Result<(), EmojiPackError> {
    if bytes.len() > MAX_EMOTE_BYTES {
        return Err(EmojiPackError::AssetTooLarge);
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a])
        || bytes.starts_with(b"RIFF")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
    {
        return Ok(());
    }
    if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        return if is_safe_svg(bytes) {
            Ok(())
        } else {
            Err(EmojiPackError::UnsafeSvg)
        };
    }
    Err(EmojiPackError::UnsafeSignature)
}

pub fn emoji_packs_dir(paths: &crate::StorePaths) -> PathBuf {
    paths.data_dir.join("emoji-packs")
}

pub fn load_emoji_packs(paths: &crate::StorePaths) -> Result<Vec<EmojiPack>, EmojiPackError> {
    let root = emoji_packs_dir(paths);
    let entries = fs::read_dir(&root).map_err(|_| EmojiPackError::ReadFailed)?;
    let mut packs = Vec::new();
    let mut total_bytes = 0usize;
    for entry in entries {
        if packs.len() >= MAX_PACKS {
            return Err(EmojiPackError::TooManyPacks);
        }
        let entry = entry.map_err(|_| EmojiPackError::ReadFailed)?;
        let file_type = entry.file_type().map_err(|_| EmojiPackError::ReadFailed)?;
        if file_type.is_symlink() {
            return Err(EmojiPackError::SymlinkRejected);
        }
        if !file_type.is_dir() {
            continue;
        }
        let dir = entry.path();
        let manifest_path = dir.join("manifest.json");
        let metadata = fs::metadata(&manifest_path).map_err(|_| EmojiPackError::ReadFailed)?;
        if metadata.len() as usize > MAX_PACK_MANIFEST_BYTES {
            return Err(EmojiPackError::ManifestTooLarge);
        }
        let raw = fs::read(&manifest_path).map_err(|_| EmojiPackError::ReadFailed)?;
        let raw = std::str::from_utf8(&raw).map_err(|_| EmojiPackError::InvalidJson)?;
        let id = json_string_field(raw, "id").ok_or(EmojiPackError::InvalidJson)?;
        let name = json_string_field(raw, "name").unwrap_or_else(|| id.clone());
        if !valid_pack_id(&id) {
            return Err(EmojiPackError::InvalidPackId);
        }
        let nsfw = raw.contains("\"nsfw\" : true") || raw.contains("\"nsfw\":true");
        let objects = manifest_emote_objects(raw).ok_or(EmojiPackError::InvalidJson)?;
        if objects.len() > MAX_EMOTES_PER_PACK {
            return Err(EmojiPackError::TooManyEmotes);
        }
        let mut emotes = Vec::with_capacity(objects.len());
        for object in objects {
            let alias = json_string_field(&object, "alias").ok_or(EmojiPackError::InvalidJson)?;
            let file = json_string_field(&object, "file").ok_or(EmojiPackError::InvalidJson)?;
            if !valid_alias(&alias) {
                return Err(EmojiPackError::InvalidAlias);
            }
            if !safe_asset_name(&file) {
                return Err(EmojiPackError::InvalidFileName);
            }
            let asset_path = dir.join(&file);
            let canonical_asset = asset_path
                .canonicalize()
                .map_err(|_| EmojiPackError::PathTraversalRejected)?;
            let canonical_dir = dir
                .canonicalize()
                .map_err(|_| EmojiPackError::PathTraversalRejected)?;
            if !canonical_asset.starts_with(&canonical_dir) {
                return Err(EmojiPackError::PathTraversalRejected);
            }
            let asset_metadata =
                fs::symlink_metadata(&asset_path).map_err(|_| EmojiPackError::ReadFailed)?;
            if asset_metadata.file_type().is_symlink() {
                return Err(EmojiPackError::SymlinkRejected);
            }
            let bytes = fs::read(&asset_path).map_err(|_| EmojiPackError::ReadFailed)?;
            validate_asset(&bytes)?;
            total_bytes = total_bytes.saturating_add(bytes.len());
            if total_bytes > MAX_PACK_BYTES {
                return Err(EmojiPackError::AssetTooLarge);
            }
            let emote_nsfw = object.contains("\"nsfw\" : true") || object.contains("\"nsfw\":true");
            emotes.push(EmojiPackEmote {
                alias,
                file,
                tags: Vec::new(),
                nsfw: nsfw || emote_nsfw,
            });
        }
        packs.push(EmojiPack {
            id,
            name,
            nsfw,
            emotes,
        });
    }
    Ok(packs)
}
