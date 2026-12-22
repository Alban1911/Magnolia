//! Whether a container may be mounted: its findings at a mount, judged for the modes the user plays.

use super::env::LiveEnv;
use super::findings::{container_findings, pair_findings, Finding};
use super::modes::{verdict_key, GameMode};
use super::store::ContainerStore;
use super::RULES_VERSION;
use crate::catalog::ContainerWad;
use crate::files::norm_path;
use crate::formats::wad::{self, Toc};
use anyhow::{bail, Result};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// Findings of one container at one mount, judged for a set of enabled modes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validity {
    /// Everything that breaks, with the modes it breaks.
    pub findings: Vec<Finding>,
    /// The modes the user plays.
    pub enabled: Vec<GameMode>,
}

impl Validity {
    fn hits_enabled(&self, f: &Finding) -> bool {
        f.modes.iter().any(|m| self.enabled.contains(m))
    }

    /// What breaks in an enabled mode.
    pub fn errors(&self) -> Vec<String> {
        self.findings.iter().filter(|f| self.hits_enabled(f)).map(|f| f.message.clone()).collect()
    }

    /// What breaks only in disabled modes: `(mode, messages)`.
    pub fn disabled_only(&self) -> BTreeMap<GameMode, Vec<String>> {
        let mut out: BTreeMap<GameMode, Vec<String>> = BTreeMap::new();
        for f in self.findings.iter().filter(|f| !self.hits_enabled(f)) {
            for m in &f.modes {
                out.entry(*m).or_default().push(f.message.clone());
            }
        }
        out
    }

    /// Errors joined for a message (at most `n` lines).
    pub fn summary(&self, n: usize) -> String {
        let errors = self.errors();
        let mut v: Vec<String> = errors.iter().take(n).cloned().collect();
        if errors.len() > n {
            v.push(format!("... and {} more", errors.len() - n));
        }
        v.join("; ")
    }
}

impl LiveEnv<'_> {
    /// Validity of catalog container `cw` at `mount` for the enabled modes: the catalog's verdict
    /// when it applies ([`LiveEnv::catalog_findings`]), else computed (findings cached; reads the
    /// container's table of contents, downloading the container if needed).
    pub fn validity(&self, cw: &ContainerWad, mount: &str) -> Result<Validity> {
        self.judge(cw, mount, || ContainerStore::global().toc(cw))
    }

    /// [`LiveEnv::validity`] when it can be told WITHOUT downloading `cw`: from the catalog's
    /// recorded verdict, the validity cache, or a TOC already at hand
    /// ([`ContainerStore::cached_toc_only`]). `None` when only a download could tell. (Checking
    /// against another mod's co-mounted container may still read that container's original, as
    /// [`LiveEnv::validity`] does.)
    pub fn known_validity(&self, cw: &ContainerWad, mount: &str) -> Option<Validity> {
        self.judge(cw, mount, || ContainerStore::global().cached_toc_only(cw).ok_or(())).ok()
    }

    /// The validity of `cw` at `mount`; `toc` reads its table of contents, only when it is needed.
    fn judge<E>(
        &self,
        cw: &ContainerWad,
        mount: &str,
        toc: impl Fn() -> std::result::Result<Arc<Toc>, E>,
    ) -> std::result::Result<Validity, E> {
        if !self.unreadable.is_empty() {
            // Recorded verdicts predate the read failure: judge (and report) it now, uncached.
            return Ok(self.check_toc(&*toc()?, mount));
        }
        if let Some(mut findings) = self.catalog_findings(cw, mount) {
            if self.co_mounted.iter().any(|c| norm_path(&c.rel) != norm_path(mount)) {
                findings.extend(self.co_mounted_findings(&*toc()?, mount));
            }
            return Ok(Validity { findings, enabled: self.enabled.clone() });
        }
        let store = ContainerStore::global();
        let key = self.cache_key(cw, mount);
        if let Some(findings) = store.cached_validity(&key) {
            return Ok(Validity { findings, enabled: self.enabled.clone() });
        }
        let v = self.check_toc(&*toc()?, mount);
        store.store_validity(key, v.findings.clone());
        Ok(v)
    }

    /// What the verdicts of this environment depend on besides the install as Riot ships it: the content
    /// of the WADs that are not stock.
    fn signature(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for r in &self.not_stock {
            let (size, mtime) = self.index.wad(r).map(|w| (w.size, w.mtime)).unwrap_or((0, 0));
            parts.push(format!("{}:{size}:{mtime}", norm_path(r)));
        }
        // Co-mounted content (another mod's container, or a dry run's built one): its file.
        for c in &self.co_mounted {
            parts.push(format!("{}={}", norm_path(&c.rel), c.stamp));
        }
        parts.join(",")
    }

    /// Key of the findings of `cw` at `mount` in the validity cache (`prune_validity` reads its first
    /// three fields).
    fn cache_key(&self, cw: &ContainerWad, mount: &str) -> String {
        format!(
            "{RULES_VERSION}|{}|{}|{}|{}|{}|{}|{:?}",
            norm_path(&self.index.game_dir().to_string_lossy()),
            self.index.fingerprint(),
            self.locale,
            cw.id,
            norm_path(mount),
            self.signature(),
            self.universe
        )
    }

    /// See [`verdict_key`].
    pub(crate) fn verdict_key(&self) -> String {
        verdict_key(self.index.fingerprint(), &self.locale, &self.universe, &self.not_stock)
    }

    /// The findings the catalog refresh recorded for `cw` at `mount` ([`container_findings`]),
    /// when it recorded them under this environment's [`LiveEnv::verdict_key`]; `None` otherwise.
    pub(crate) fn catalog_findings(&self, cw: &ContainerWad, mount: &str) -> Option<Vec<Finding>> {
        if cw.verdict_key.is_empty() || cw.verdict_key != self.verdict_key() {
            return None;
        }
        cw.verdicts.iter().find(|v| norm_path(&v.mount) == norm_path(mount)).map(|v| v.findings.clone())
    }

    /// Check a container TOC that would replace `mount` (see the module docs for the rules).
    pub fn check_toc(&self, ctoc: &Toc, mount: &str) -> Validity {
        let ex = self.excluded_for(mount);
        let ex_refs: Vec<&str> = ex.iter().map(String::as_str).collect();
        let mut findings = container_findings(self.index, &self.locale, ctoc, mount, &ex_refs, &self.universe);
        findings.extend(self.co_mounted_findings(ctoc, mount));
        Validity { findings, enabled: self.enabled.clone() }
    }

    /// Apply-time gate: check the downloaded container file at `path` (uncached) before anything
    /// is written; fails with every reason that hits an enabled mode.
    pub fn recheck_file(&self, label: &str, path: &Path, mount: &str, others: &[(&str, &Toc)]) -> Result<()> {
        let toc = wad::read_toc(path)?;
        let v = self.check_toc(&toc, mount);
        let mut errors = v.errors();
        for (m, t) in others {
            errors.extend(self.pair_errors(&toc, mount, t, m));
        }
        if !errors.is_empty() {
            bail!(
                "container {label} cannot be mounted at {mount} on this install (checked against the live game files):\n  - {}",
                errors.join("\n  - ")
            );
        }
        eprintln!("[LIVE ] {label} -> {mount}: checked against the live install, OK");
        Ok(())
    }

    /// See [`pair_findings`].
    pub fn pair_errors(&self, a: &Toc, a_mount: &str, b: &Toc, b_mount: &str) -> Vec<String> {
        pair_findings(self.index, &self.locale, a, a_mount, b, b_mount)
    }
}
