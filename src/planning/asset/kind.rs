//! What kind of file a mod entry is, by its content first and its name second.

/// Kind of an asset file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetKind {
    PropBin,
    Tex,
    Dds,
    Skn,
    Skl,
    Anim,
    Mesh,
    AudioBnk,
    AudioWpk,
    Other,
}

impl AssetKind {
    pub fn is_audio(self) -> bool {
        matches!(self, AssetKind::AudioBnk | AssetKind::AudioWpk)
    }
}

/// The kind of a file: its magic bytes decide, then the extension of `path_hint`, then the look of a
/// sound pack without magic bytes.
pub fn classify_asset(data: &[u8], path_hint: Option<&str>) -> AssetKind {
    by_magic(data)
        .or_else(|| path_hint.and_then(by_extension))
        .or_else(|| is_bare_wpk(data).then_some(AssetKind::AudioWpk))
        .unwrap_or(AssetKind::Other)
}

fn by_magic(data: &[u8]) -> Option<AssetKind> {
    let (magic, next) = (data.get(..4)?, data.get(4..8));
    match magic {
        b"PROP" | b"PTCH" => return Some(AssetKind::PropBin),
        b"TEX\0" => return Some(AssetKind::Tex),
        b"DDS " => return Some(AssetKind::Dds),
        [0x33, 0x22, 0x11, 0x00] => return Some(AssetKind::Skn),
        b"BKHD" => return Some(AssetKind::AudioBnk),
        _ => {}
    }
    match (magic, next?) {
        (b"r3d2", b"sklt") | (_, [0xC3, 0x4F, 0xFD, 0x22]) => Some(AssetKind::Skl),
        (b"r3d2", b"canm" | b"anmd") => Some(AssetKind::Anim),
        (b"r3d2", b"Mesh") => Some(AssetKind::Mesh),
        // A Wwise pack: a version number instead of letters.
        (b"r3d2", v) if !v.iter().all(u8::is_ascii_alphabetic) => Some(AssetKind::AudioWpk),
        _ => None,
    }
}

fn by_extension(path: &str) -> Option<AssetKind> {
    match path.to_ascii_lowercase().rsplit_once('.')?.1 {
        "wpk" => Some(AssetKind::AudioWpk),
        "bnk" => Some(AssetKind::AudioBnk),
        "skl" => Some(AssetKind::Skl),
        "skn" => Some(AssetKind::Skn),
        "anm" => Some(AssetKind::Anim),
        "scb" | "sco" => Some(AssetKind::Mesh),
        _ => None,
    }
}

/// A sound pack without its magic bytes: version 1, a plausible number of sounds and first offset.
fn is_bare_wpk(data: &[u8]) -> bool {
    let u32_at = |i: usize| Some(u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?));
    let (Some(version), Some(count), Some(first)) = (u32_at(0), u32_at(4), u32_at(8)) else { return false };
    version == 1 && (1..=20_000).contains(&count) && (first as usize) < data.len() && first >= 8 + count * 4
}
