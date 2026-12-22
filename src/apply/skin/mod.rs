//! The skin of one champion as a part of a mod ([`SkinPart`]): the skin analysis
//! (`asset::analyze_skin`) and what the skin writes (`planning::skin::SkinItems`) once, then a plan
//! in whatever container slots it is given: mod files and rewritten BINs written in place into their
//! stock slots, relocated files in container slots, one-dependency stubs in the stock slots of
//! hosted BINs. Every slot write goes through `slotprep::prepare_for_slot` (one TEX/DDS rule, exact
//! size + XXH3 checksum).

mod checks;
mod deps;
mod part;
mod rename;

pub(crate) use part::SkinPart;

#[cfg(test)]
mod tests;
