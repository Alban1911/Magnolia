//! Custom shaders shipped by mods: detection, unused TFT shader slot discovery in stock
//! `ShaderCache.dx11.wad.client`, `objectPath` rewriting, and stack-wide host allocation.
//!
//! A material names its shader by the FNV-1a hash of a `CustomShaderDef` (or `FixedShaderDef`)
//! object, and that object holds the shader's name as text (`objectPath`). From `objectPath`, the
//! game builds the compiled file paths under `assets/shaders/generated/<objectPath>.<stage><sep>[_<bundle>]`
//! (`TOC3.0` lists + DXBC bundles). Nothing in the compiled files embeds `objectPath` (permutation
//! hashes in `TOC3.0` hash only active macro defines).
//!
//! Magnolia installs custom shaders by allocating each one an unused TFT shader in stock
//! `DATA/FINAL/ShaderCache.dx11.wad.client` (type-3 zstd entries whose chunks no other entry shares
//! and that no League BIN references, found the way `planning::spare_slots` finds its slots),
//! writing the mod's compiled shader files into those slots via standard `StockSlotPatch`es, and
//! rewriting `CustomShaderDef::objectPath` in the mod's BINs to that host shader's name (keeping
//! `BinObject::path_hash` unchanged so every material link resolves to the mod's definition).

mod compiled;
mod detect;
mod hosts;
mod rewrite;
mod spare;
mod uses;

pub use detect::{extract_custom_shaders, CustomShader, OwnShaders};
pub use hosts::{
    fit_shader_slot_bytes, solve_shader_hosts, spare_fits_need, spare_fits_shader_bytes, stand_in_shader_path,
    ShaderNeed,
};
pub use rewrite::{bin_defines_any_shader, rewrite_shader_object_paths, shader_rewrite_growth, ShaderHosts};
pub use spare::{hides_shader_cache, spare_shaders, SpareShader};
pub use uses::used_by;

/// Game-relative path of the DX11 compiled shader cache WAD.
pub const SHADER_CACHE_WAD: &str = "DATA/FINAL/ShaderCache.dx11.wad.client";
/// Game-relative path of the stock shader definitions WAD.
pub const SHADERS_DEF_WAD: &str = "DATA/FINAL/Shaders/Shaders.wad.client";

#[cfg(test)]
pub(crate) mod tests;
