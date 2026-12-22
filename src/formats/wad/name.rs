//! WAD file names and the locale they carry.

/// Parsed WAD file name, e.g. `Ahri.fr_FR.wad.client` or `UI.ja_JP.wad.client`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WadName {
    /// Whole file name, lowercase (`ahri.fr_fr.wad.client`).
    pub file_lower: String,
    /// Lowercase name without the locale segment and the `.wad.client` / `.wad` suffix
    /// (`ahri`, `ui`, `shadercache.dx11`).
    pub stem: String,
    /// Locale segment in Riot's canonical `ll_CC` form (`fr_FR`), if the name has one.
    pub locale: Option<String>,
}

impl WadName {
    /// Parse a WAD file name (a path is accepted; only its last component is used).
    /// Returns `None` unless the name ends in `.wad.client` or `.wad` (case-insensitive).
    ///
    /// The locale is the dot-segment right before the suffix when it looks like `ll_cc`
    /// (two ASCII letters, `_`, two ASCII letters, any case).
    pub fn parse(file_name: &str) -> Option<WadName> {
        let base = file_name.replace('\\', "/");
        let base = base.rsplit('/').next().unwrap_or(&base);
        let file_lower = base.to_ascii_lowercase();
        let body = file_lower.strip_suffix(".wad.client").or_else(|| file_lower.strip_suffix(".wad"))?;
        if body.is_empty() {
            return None;
        }
        let (stem, locale) = match body.rsplit_once('.') {
            Some((head, seg)) if is_locale_segment(seg) && !head.is_empty() => {
                (head.to_string(), Some(canonical_locale(seg)))
            }
            _ => (body.to_string(), None),
        };
        Some(WadName { file_lower, stem, locale })
    }

    /// Lowercase locale (`fr_fr`), if any.
    pub fn locale_lower(&self) -> Option<String> {
        self.locale.as_ref().map(|l| l.to_ascii_lowercase())
    }
}

/// True for `ll_cc` segments (two ASCII letters, `_`, two ASCII letters; any case).
pub fn is_locale_segment(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 5
        && b[2] == b'_'
        && b[0].is_ascii_alphabetic()
        && b[1].is_ascii_alphabetic()
        && b[3].is_ascii_alphabetic()
        && b[4].is_ascii_alphabetic()
}

/// Riot's canonical locale spelling: lowercase language, uppercase country (`fr_fr` -> `fr_FR`).
pub fn canonical_locale(seg: &str) -> String {
    let (l, c) = seg.split_at(2);
    format!("{}{}", l.to_ascii_lowercase(), c.to_ascii_uppercase())
}
