//! The compiled files of a shader: their names, and what their `TOC3.0` index says.

use serde::{Deserialize, Serialize};

/// Folder of compiled shader files in `ShaderCache.dx11.wad.client`.
pub(super) const COMPILED_PREFIX: &str = "assets/shaders/generated/";

/// What follows the stage in the names of DX11 files: on current patches, and on older ones.
pub(super) const SEPARATORS: [&str; 2] = ["-dx11", ".dx11"];

/// Shader pipeline stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ShaderStage {
    Vs,
    Ps,
    Cs,
}

impl ShaderStage {
    pub const ALL: [ShaderStage; 3] = [ShaderStage::Vs, ShaderStage::Ps, ShaderStage::Cs];

    pub fn as_str(self) -> &'static str {
        match self {
            ShaderStage::Vs => "vs",
            ShaderStage::Ps => "ps",
            ShaderStage::Cs => "cs",
        }
    }

    pub fn from_str_tag(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|stage| stage.as_str() == s)
    }
}

/// Identifies one compiled file of a shader: either its `TOC3.0` index (`bundle == None`) or one
/// 100-shader DXBC bundle (`bundle == Some(0)`, `Some(100)`, ...).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ShaderFileKey {
    pub stage: ShaderStage,
    pub bundle: Option<u32>,
}

impl ShaderFileKey {
    /// The `TOC3.0` index of `stage`.
    pub fn index(stage: ShaderStage) -> ShaderFileKey {
        ShaderFileKey { stage, bundle: None }
    }

    /// Suffix after `<objectPath>` for `sep` (`"-dx11"` or `".dx11"`), e.g. `".vs-dx11"` or `".ps-dx11_0"`.
    pub fn suffix(self, sep: &str) -> String {
        match self.bundle {
            None => format!(".{}{sep}", self.stage.as_str()),
            Some(n) => format!(".{}{sep}_{n}", self.stage.as_str()),
        }
    }

    /// Full WAD asset path under `assets/shaders/generated/`, lowercase.
    pub fn asset_path(self, object_path_lower: &str, sep: &str) -> String {
        format!("{COMPILED_PREFIX}{object_path_lower}{}", self.suffix(sep))
    }
}

/// Parse the suffix after `assets/shaders/generated/<shader_lower>.` into `(ShaderFileKey, separator)`.
/// Accepts `vs|ps|cs` followed by `-dx11` or `.dx11`, optionally followed by `_<u32>`.
pub(super) fn parse_compiled_suffix(tail: &str) -> Option<(ShaderFileKey, &'static str)> {
    let stage = ShaderStage::from_str_tag(tail.get(..2)?)?;
    let (sep, rest) = SEPARATORS.into_iter().find_map(|sep| Some((sep, tail[2..].strip_prefix(sep)?)))?;
    if rest.is_empty() {
        return Some((ShaderFileKey::index(stage), sep));
    }
    let digits = rest.strip_prefix('_').filter(|d| d.bytes().all(|b| b.is_ascii_digit()))?;
    Some((ShaderFileKey { stage, bundle: Some(digits.parse().ok()?) }, sep))
}

/// How many bundled shaders a Riot `TOC3.0` index file declares; `None` when the file is damaged.
pub(super) fn bundled_shaders(index_file: &[u8]) -> Option<u32> {
    fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (head, tail) = (rest.get(..n)?, rest.get(n..)?);
        *rest = tail;
        Some(head)
    }
    fn number(rest: &mut &[u8]) -> Option<u32> {
        Some(u32::from_le_bytes(take(rest, 4)?.try_into().ok()?))
    }
    fn text<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
        let len = number(rest)? as usize;
        take(rest, len)
    }
    let rest = &mut index_file.strip_prefix(b"\x06\x00\x00\x00TOC3.0")?;
    let [shaders, defines, bundled, _stage] = [number(rest)?, number(rest)?, number(rest)?, number(rest)?];
    if text(rest)? != b"baseDefines" {
        return None;
    }
    for _ in 0..defines {
        let (_name, _value) = (text(rest)?, text(rest)?);
    }
    // Then per shader an 8-byte hash and the 4-byte number of its code.
    (text(rest)? == b"shaders" && rest.len() >= (shaders as usize).checked_mul(12)?).then_some(bundled)
}

/// The bundle offsets (`0`, `100`, `200`, ...) of `bundled` shaders.
pub(super) fn bundles(bundled: u32) -> impl Iterator<Item = u32> {
    (0..bundled).step_by(100)
}
