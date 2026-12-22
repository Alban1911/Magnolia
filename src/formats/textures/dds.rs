//! DDS headers: reading a plain one, and writing the one a TEX converts to.

use super::*;

pub(super) const DDSD_MIPMAPCOUNT: u32 = 0x2_0000;
pub(super) const DDSD_PITCH: u32 = 0x8;
pub(super) const DDSD_LINEARSIZE: u32 = 0x8_0000;
pub(super) const DDSCAPS_COMPLEX: u32 = 0x8;
pub(super) const DDSCAPS_MIPMAP: u32 = 0x40_0000;
pub(super) const DDPF_ALPHAPIXELS: u32 = 0x1;
pub(super) const DDPF_FOURCC: u32 = 0x4;
pub(super) const DDPF_RGB: u32 = 0x40;
/// `dwCaps2` of a cubemap or a volume texture.
pub(super) const DDSCAPS2_NOT_2D: u32 = 0x200 | 0x20_0000;

/// Where each field starts in the file, the magic included.
pub(super) mod at {
    pub const FLAGS: usize = 8;
    pub const HEIGHT: usize = 12;
    pub const WIDTH: usize = 16;
    /// Bytes of the top level, or of one row of an uncompressed one.
    pub const PITCH: usize = 20;
    pub const DEPTH: usize = 24;
    pub const MIP_COUNT: usize = 28;
    pub const PF_SIZE: usize = 76;
    pub const PF_FLAGS: usize = 80;
    pub const FOURCC: usize = 84;
    pub const BIT_COUNT: usize = 88;
    /// Red, green, blue and alpha masks, 4 bytes each.
    pub const MASKS: usize = 92;
    pub const CAPS: usize = 108;
    pub const CAPS2: usize = 112;
    /// First byte after the header.
    pub const DATA: usize = 128;
}

pub(super) fn put32(d: &mut [u8], o: usize, v: u32) {
    d[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// Pixel format of a DDS with a plain 128-byte header (no DX10 extension).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PlainDdsFmt {
    Dxt1,
    Dxt3,
    Dxt5,
    /// Uncompressed 32-bit pixels: R, G, B, A masks and whether `DDPF_ALPHAPIXELS` is set.
    Rgb32 {
        masks: [u32; 4],
        alpha: bool,
    },
}

impl PlainDdsFmt {
    pub(super) fn block(self) -> Block {
        match self {
            PlainDdsFmt::Dxt1 => BLOCK_DXT1,
            PlainDdsFmt::Dxt3 | PlainDdsFmt::Dxt5 => BLOCK_DXT5,
            PlainDdsFmt::Rgb32 { .. } => BLOCK_RGBA8,
        }
    }
}

/// Validated view of a plain single 2D DDS whose declared mip levels are all present.
pub(super) struct PlainDds {
    pub(super) w: u32,
    pub(super) h: u32,
    /// `dwMipMapCount` as stored (0 and 1 both mean a single level).
    pub(super) mip_raw: u32,
    pub(super) fmt: PlainDdsFmt,
    /// Byte size of each declared level, largest first (data starts at byte 128).
    pub(super) sizes: Vec<usize>,
}

pub(super) fn plain_dds(d: &[u8]) -> Option<PlainDds> {
    if d.len() < at::DATA || &d[..4] != DDS_MAGIC {
        return None;
    }
    let (w, h) = (u32_at(d, at::WIDTH), u32_at(d, at::HEIGHT));
    if w == 0 || h == 0 || w > 0xFFFF || h > 0xFFFF {
        return None;
    }
    let volume = u32_at(d, at::FLAGS) & 0x80_0000 != 0 && u32_at(d, at::DEPTH) > 1;
    if u32_at(d, at::CAPS2) & DDSCAPS2_NOT_2D != 0 || volume {
        return None;
    }
    let pf_flags = u32_at(d, at::PF_FLAGS);
    let fmt = if pf_flags & DDPF_FOURCC != 0 {
        match &d[at::FOURCC..at::FOURCC + 4] {
            b"DXT1" => PlainDdsFmt::Dxt1,
            b"DXT3" => PlainDdsFmt::Dxt3,
            b"DXT5" => PlainDdsFmt::Dxt5,
            _ => return None, // DX10 and every other FourCC
        }
    } else if pf_flags & DDPF_RGB != 0 && u32_at(d, at::BIT_COUNT) == 32 {
        PlainDdsFmt::Rgb32 {
            masks: std::array::from_fn(|i| u32_at(d, at::MASKS + 4 * i)),
            alpha: pf_flags & DDPF_ALPHAPIXELS != 0,
        }
    } else {
        return None;
    };
    let mip_raw = u32_at(d, at::MIP_COUNT);
    let levels = mip_raw.max(1) as usize;
    if levels > full_chain(w, h) {
        return None;
    }
    let sizes = level_sizes(w, h, fmt.block(), levels);
    if d.len() - at::DATA < sizes.iter().sum::<usize>() {
        return None;
    }
    Some(PlainDds { w, h, mip_raw, fmt, sizes })
}

/// Losslessly convert a Riot `TEX\0` blob into a standard Microsoft `DDS ` blob.
/// Errors (never guesses) for formats without a DDS equivalent, for formats whose DDS header no
/// stock `.dds` uses (BC7, BC5: see the module docs) and for non-2D resources.
pub fn tex_to_dds(tex: &[u8]) -> Result<Vec<u8>> {
    let info = tex_info(tex)?;
    let TexInfo { w, h, fmt, has_mips, .. } = info;
    let fourcc = match fmt {
        TEX_FMT_DXT1 => Some(b"DXT1"),
        TEX_FMT_DXT5 => Some(b"DXT5"),
        TEX_FMT_BGRA8 => None,
        _ => bail!(
            "TEX format {fmt} ({}) has no DDS form the game is known to read (no stock .dds uses a {} header), so this TEX cannot be padded or put in a raw slot: it only fits a slot of exactly its size",
            tex_format_name(fmt),
            if fmt == TEX_FMT_BC7 { "DX10/BC7" } else { "BC5/ATI2" }
        ),
    };
    let res = tex[10];
    if res != TEX_RES_2D {
        bail!(
            "TEX resource type {res} ({}) has no DDS equivalent; only plain 2D textures (type 0) convert",
            if res == 3 { "texture array" } else { "unknown" }
        );
    }

    let sizes = info.level_sizes();
    let total: usize = sizes.iter().sum();
    let pixel_data = &tex[12..];
    if pixel_data.len() < total {
        bail!("truncated TEX pixel data ({} < {total} for {w}x{h} fmt={fmt} mips={has_mips})", pixel_data.len());
    }

    let mut dds = Vec::with_capacity(at::DATA + total);
    dds.resize(at::DATA, 0);
    dds[..4].copy_from_slice(DDS_MAGIC);
    put32(&mut dds, 4, 124); // header size
    let mut flags = 0x1 | 0x2 | 0x4 | 0x1000; // CAPS | HEIGHT | WIDTH | PIXELFORMAT
    let mut caps = 0x1000; // DDSCAPS_TEXTURE
    if has_mips {
        flags |= DDSD_MIPMAPCOUNT;
        caps |= DDSCAPS_COMPLEX | DDSCAPS_MIPMAP;
    }
    put32(&mut dds, at::HEIGHT, h);
    put32(&mut dds, at::WIDTH, w);
    put32(&mut dds, at::MIP_COUNT, sizes.len() as u32);
    put32(&mut dds, at::PF_SIZE, 32);
    if let Some(cc) = fourcc {
        flags |= DDSD_LINEARSIZE;
        put32(&mut dds, at::PITCH, sizes[0] as u32);
        put32(&mut dds, at::PF_FLAGS, DDPF_FOURCC);
        dds[at::FOURCC..at::FOURCC + 4].copy_from_slice(cc);
    } else {
        flags |= DDSD_PITCH;
        put32(&mut dds, at::PITCH, w * 4);
        put32(&mut dds, at::PF_FLAGS, DDPF_RGB | DDPF_ALPHAPIXELS);
        put32(&mut dds, at::BIT_COUNT, 32);
        for (i, mask) in [0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0xFF00_0000].into_iter().enumerate() {
            put32(&mut dds, at::MASKS + 4 * i, mask);
        }
    }
    put32(&mut dds, at::FLAGS, flags);
    put32(&mut dds, at::CAPS, caps);

    // The largest level is last in a TEX and first in a DDS.
    let mut end = total;
    for size in sizes {
        dds.extend_from_slice(&pixel_data[end - size..end]);
        end -= size;
    }
    Ok(dds)
}
