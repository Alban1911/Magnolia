//! What the tests of the apply state share: made-up installs, containers, mods and states.

use crate::apply::state::container::{sha256_bytes, wad_layout};
use crate::apply::state::dry_run::verify_chunk;
use crate::apply::state::*;
use crate::catalog::{Catalog, ContainerSlot, ContainerWad};
use crate::files::norm_path;
use crate::formats::wad;
use crate::game::index::GameIndex;
use crate::game::livecheck::ContainerStore;
use crate::planning::overrides::test_support::{fake_install, noise};
use crate::planning::stack_solver::env::StackEnv;
use crate::planning::stack_solver::lab::{apply_stack, replay};
use crate::planning::stack_solver::open::OpenMod;
use crate::planning::stack_solver::{conditions_in, solve_on_top, ModConditions, ModDescriptor, StackSolution};
use anyhow::Result;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub(super) const LOCALE: &str = "fr_FR";
/// The mounts a container may go over.
pub(super) const MOUNTS: [&str; 3] = [
    "DATA/FINAL/Audio.wad.client",
    "DATA/FINAL/Maps/Shipping/Common.fr_FR.wad.client",
    "DATA/FINAL/UI.fr_FR.wad.client",
];

/// Files of a WAD: `(path, stored type, content)`.
pub(super) type Files = Vec<(String, u8, Vec<u8>)>;

/// [`fake_install`] with owned paths.
pub(super) fn install<W: AsRef<str>>(root: &Path, wads: &[(W, Files)]) {
    let borrowed: Vec<(&str, Vec<(&str, u8, Vec<u8>)>)> = wads
        .iter()
        .map(|(w, v)| (w.as_ref(), v.iter().map(|(p, t, d)| (p.as_str(), *t, d.clone())).collect()))
        .collect();
    fake_install(root, &borrowed);
}

/// Every file under `dir` with its bytes.
pub(super) fn files_under(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in fs::read_dir(d).unwrap().flatten() {
            if e.path().is_dir() {
                todo.push(e.path());
            } else {
                out.insert(e.path(), fs::read(e.path()).unwrap());
            }
        }
    }
    out
}

/// Put the original file of the catalog container `cw` in the download cache `cache`.
pub(crate) fn cache_container(cache: &Path, cw: &ContainerWad, bytes: &[u8]) -> PathBuf {
    let p = cache.join("wads").join(format!("{}_{}", cw.patch, cw.wad_path.replace('/', "_")));
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(&p, bytes).unwrap();
    ContainerStore::global().insert_file(&cw.id, &p);
    p
}

/// A made-up League folder with a state folder next to it (never the real install), deleted when dropped.
pub(super) struct Fake {
    pub(super) root: PathBuf,
    pub(super) game: PathBuf,
    pub(super) state: PathBuf,
    pub(super) backups: PathBuf,
}

impl Drop for Fake {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).ok();
    }
}

impl Fake {
    pub(super) fn new(name: &str) -> Fake {
        let root = crate::planning::test_support::fresh_dir(name);
        let (game, state) = (root.join("Game"), root.join("state"));
        let backups = state.join("backups");
        fs::create_dir_all(game.join("DATA/FINAL/Champions")).unwrap();
        fs::create_dir_all(&backups).unwrap();
        fs::create_dir_all(state.join("built")).unwrap();
        Fake { root, game, state, backups }
    }

    /// A champion WAD with 3 chunks; Magnolia "patched" chunk 1. Returns the backup record, the WAD
    /// path, and the original and the written bytes.
    pub(super) fn patched(
        &self,
        wad: &str,
        owner: &str,
        record_written: bool,
    ) -> (PatchedSlotBackup, PathBuf, Vec<u8>, Vec<u8>) {
        let rel = format!("DATA/FINAL/Champions/{wad}");
        let chunks = [(1, b"aaaa".to_vec()), (2, ORIGINAL.to_vec()), (3, b"cccc".to_vec())];
        let mut ps = self.patch(&rel, &chunks, &format!("{wad}.chunk"), owner);
        if !record_written {
            (ps.written_sha256, ps.wad_layout) = (String::new(), String::new());
        }
        (ps, self.game.join(&rel), ORIGINAL.to_vec(), WRITTEN.to_vec())
    }

    /// A WAD of `chunks` whose second one, [`ORIGINAL`], was overwritten with [`WRITTEN`].
    pub(super) fn patch(&self, rel: &str, chunks: &[(u64, Vec<u8>)], backup: &str, owner: &str) -> PatchedSlotBackup {
        let (bytes, at) = fake_wad(chunks);
        let (path, bak) = (self.game.join(rel), self.backups.join(backup));
        fs::write(&path, bytes).unwrap();
        write_at(&path, at[1].0, WRITTEN);
        fs::write(&bak, ORIGINAL).unwrap();
        PatchedSlotBackup {
            target_rel: rel.into(),
            slot_offset: at[1].0,
            slot_csz: at[1].1,
            backup_chunk_path: bak.to_string_lossy().into_owned(),
            orig_chunk_sha256: sha256_bytes(ORIGINAL),
            stub_link_path: "x".into(),
            owner_mod: owner.into(),
            written_sha256: sha256_bytes(WRITTEN),
            wad_layout: wad_layout(&path).unwrap(),
            ..Default::default()
        }
    }

    /// A mount WAD replaced by a "built container" (here: a plain copy). Returns the record.
    pub(super) fn replaced(&self, wad: &str, owner: &str) -> (ReplacedWadBackup, PathBuf) {
        let (orig, _) = fake_wad(&[(10, b"stock-content".to_vec())]);
        self.replace(&format!("DATA/FINAL/{wad}"), &orig, &format!("{wad}.bak"), wad, owner)
    }

    /// The WAD `rel`, which held `orig`, replaced by a container built in the file `built`.
    pub(super) fn replace(
        &self,
        rel: &str,
        orig: &[u8],
        backup: &str,
        built: &str,
        owner: &str,
    ) -> (ReplacedWadBackup, PathBuf) {
        let (container, _) = fake_wad(&[(11, b"container-content".to_vec())]);
        let (target, bak) = (self.game.join(rel), self.backups.join(backup));
        let built_path = self.state.join("built").join(built);
        fs::write(&bak, orig).unwrap();
        fs::write(&built_path, &container).unwrap();
        fs::write(&target, &container).unwrap();
        let rw = ReplacedWadBackup {
            target_rel: rel.into(),
            backup_path: bak.to_string_lossy().into_owned(),
            orig_sha256: sha256_bytes(orig),
            built_wad_path: built_path.to_string_lossy().into_owned(),
            container_id: "c".into(),
            owner_mod: owner.into(),
            built_sha256: sha256_bytes(&container),
            built_layout: wad_layout(&built_path).unwrap(),
            ..Default::default()
        };
        (rw, target)
    }

    /// A state of this install with the mods `C:/mods/<name>.fantome`.
    pub(super) fn state_of(&self, mods: &[&str]) -> ActiveState {
        ActiveState {
            game_dir: self.game.to_string_lossy().into_owned(),
            applied_mods: mods.iter().map(|m| entry(m, &format!("C:/mods/{m}.fantome"))).collect(),
            ..Default::default()
        }
    }

    /// Write `st` as the state file; returns the state folder.
    pub(super) fn write_state(&self, st: &ActiveState) -> PathBuf {
        fs::write(self.state.join("active_state.json"), serde_json::to_string_pretty(st).unwrap()).unwrap();
        self.state.clone()
    }
}

pub(super) const ORIGINAL: &[u8] = b"ORIGINAL-CHUNK-16";
pub(super) const WRITTEN: &[u8] = b"MAGNOLIA-STUB-016";

pub(super) fn entry(name: &str, mod_path: &str) -> AppliedModEntry {
    AppliedModEntry { mod_name: name.into(), mod_path: mod_path.into(), champion: name.into(), skin_id: 0 }
}

/// A state with `mods` mods and one container per backup file name of `files`.
pub(super) fn state_with(files: &[&str], mods: usize) -> ActiveState {
    ActiveState {
        applied_mods: (0..mods).map(|i| entry(&format!("m{i}"), &format!("C:/m{i}.fantome"))).collect(),
        replaced_wads: files
            .iter()
            .map(|f| ReplacedWadBackup {
                target_rel: "t".into(),
                backup_path: format!("C:/state/backups/{f}"),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

/// A state of the install `game` with containers mounted at `mounts` by one mod.
pub(crate) fn state_holding(game: &Path, mounts: &[&str]) -> ActiveState {
    let mut st = state_with(&mounts.iter().map(|_| "s0_x").collect::<Vec<_>>(), 1);
    st.game_dir = game.to_string_lossy().into_owned();
    for (rw, m) in st.replaced_wads.iter_mut().zip(mounts) {
        rw.target_rel = m.to_string();
    }
    st
}

/// A state of the install `game` where a mod patched a slot of `rel` in place.
pub(crate) fn state_patching(game: &Path, rel: &str) -> ActiveState {
    let mut st = state_holding(game, &[]);
    st.patched_slots.push(PatchedSlotBackup {
        target_rel: rel.into(),
        owner_mod: "C:/m0.fantome".into(),
        ..Default::default()
    });
    st
}

/// A fake v3.4 WAD: header + TOC + the given chunks; returns the bytes and `(offset, csz)` per chunk.
pub(super) fn fake_wad(chunks: &[(u64, Vec<u8>)]) -> (Vec<u8>, Vec<(u64, usize)>) {
    let data_start = wad::V3_HEADER_LEN + chunks.len() * 32;
    let mut out = vec![0u8; wad::V3_HEADER_LEN];
    out[0..4].copy_from_slice(&[b'R', b'W', 3, 4]);
    out[268..272].copy_from_slice(&(chunks.len() as u32).to_le_bytes());
    let mut off = data_start;
    let mut where_ = Vec::new();
    for (h, c) in chunks {
        let mut e = [0u8; 32];
        e[0..8].copy_from_slice(&h.to_le_bytes());
        e[8..12].copy_from_slice(&(off as u32).to_le_bytes());
        e[12..16].copy_from_slice(&(c.len() as u32).to_le_bytes());
        e[16..20].copy_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(&e);
        where_.push((off as u64, c.len()));
        off += c.len();
    }
    for (_, c) in chunks {
        out.extend_from_slice(c);
    }
    (out, where_)
}

pub(super) fn write_at(path: &Path, off: u64, bytes: &[u8]) {
    let mut f = OpenOptions::new().write(true).open(path).unwrap();
    f.seek(SeekFrom::Start(off)).unwrap();
    f.write_all(bytes).unwrap();
}

/// The bytes a slot record's WAD at `path` holds now.
pub(super) fn slot_now(path: &Path, ps: &PatchedSlotBackup) -> Vec<u8> {
    let mut f = File::open(path).unwrap();
    f.seek(SeekFrom::Start(ps.slot_offset)).unwrap();
    let mut b = vec![0u8; ps.slot_csz];
    f.read_exact(&mut b).unwrap();
    b
}

/// An install to apply whole mods to, with containers in its catalog. Its mods go by name: mod `m` is the
/// archive `m.fantome` next to the install.
pub(super) struct Stage {
    pub(super) fk: Fake,
    pub(super) cat: Catalog,
    /// Every game file as it was.
    pub(super) stock: BTreeMap<PathBuf, Vec<u8>>,
}

impl Stage {
    /// An install of the WADs `wads` and a stock file at each of [`MOUNTS`], with the containers
    /// `containers` (file name, files).
    pub(super) fn with(name: &str, mut wads: Vec<(&str, Files)>, containers: &[(String, Files)]) -> Stage {
        let fk = Fake::new(name);
        for (i, m) in MOUNTS.iter().enumerate() {
            wads.push((m, vec![(format!("assets/stock/{i}.bin"), 3, noise(b"PROP", 300, i as u32))]));
        }
        install(&fk.game, &wads);
        // The patch the install is of, whatever is mounted.
        fs::write(fk.game.join("content-metadata.json"), r#"{"version":"16.24"}"#).unwrap();
        let originals = fk.root.join("containers");
        install(&originals, containers);
        let wads = containers
            .iter()
            .map(|(file, slots)| {
                let bytes = fs::read(originals.join(file)).unwrap();
                let toc = wad::Toc::parse(&bytes).unwrap();
                let slot = |(p, t, _): &(String, u8, Vec<u8>)| {
                    let e = toc.get(wad::path_hash(p)).unwrap();
                    let h = format!("{:016x}", e.path_hash);
                    ContainerSlot { p: p.clone(), h, t: *t, u: e.usz as u64, c: e.csz as u64 }
                };
                let cw = ContainerWad {
                    id: format!("{name}-{file}"),
                    patch: "1.0".into(),
                    wad_path: file.clone(),
                    size_bytes: bytes.len() as u64,
                    slots: slots.iter().map(slot).collect(),
                    ..Default::default()
                };
                cache_container(&fk.state.join("cache"), &cw, &bytes);
                cw
            })
            .collect();
        let stock = files_under(&fk.game);
        Stage { fk, cat: Catalog { wads, ..Default::default() }, stock }
    }

    pub(super) fn mod_path(&self, m: &str) -> PathBuf {
        self.fk.root.join(format!("{m}.fantome"))
    }

    /// Write mod `m` with the files `(WAD, path in it, content)` and the `game_data.yaml` given.
    pub(super) fn pack(&self, m: &str, game_data: Option<&str>, files: &[(&str, String, Vec<u8>)]) -> PathBuf {
        let path = self.mod_path(m);
        let mut z = zip::ZipWriter::new(File::create(&path).unwrap());
        let mut put = |name: &str, data: &[u8]| {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(data).unwrap();
        };
        let info = format!(r#"{{"Name":"mod {m}","Author":"t","Version":"1","Description":""}}"#);
        put("META/info.json", info.as_bytes());
        if let Some(yaml) = game_data {
            put("META/game_data/base/game_data.yaml", yaml.as_bytes());
        }
        for (wad, inner, data) in files {
            put(&format!("WAD/{}/{inner}", wad.rsplit('/').next().unwrap()), data);
        }
        z.finish().unwrap();
        path
    }

    pub(super) fn desc(&self, m: &str) -> ModDescriptor {
        ModDescriptor {
            id: m.into(),
            name: m.into(),
            mod_path: self.mod_path(m),
            reduction: 0,
            lossless: false,
            without: Vec::new(),
            under: Vec::new(),
        }
    }

    pub(super) fn index(&self) -> GameIndex {
        stock_index(&self.fk.game, &self.fk.state).unwrap()
    }

    pub(super) fn env<'a>(&'a self, index: &'a GameIndex) -> StackEnv<'a> {
        StackEnv::new(index, &self.cat, LOCALE)
    }

    pub(super) fn applier(&self, dry_run: bool) -> Applier<'_> {
        Applier::new(&self.cat, &self.fk.game, &self.fk.state, LOCALE, dry_run).unwrap()
    }

    /// What `mods` need on the install `env`.
    pub(super) fn conditions(&self, mods: &[&str], env: &StackEnv) -> Result<Vec<ModConditions>> {
        mods.iter().map(|m| conditions_in(&self.desc(m), env)).collect()
    }

    /// What mod `m` needs on the install without mods.
    pub(super) fn needs(&self, m: &str) -> Result<ModConditions> {
        let index = pristine_index(&self.fk.game, &self.fk.state)?;
        Ok(self.conditions(&[m], &self.env(&index))?.remove(0))
    }

    /// Plan `mods` together on the stock install and apply them.
    pub(super) fn apply(&self, mods: &[&str]) -> Result<(StackSolution, Vec<ApplyOutcome>)> {
        let index = self.index();
        let env = self.env(&index);
        apply_stack(&self.conditions(mods, &env)?, &env, &self.fk.state, false)
    }

    /// Put `mods` next to those applied, from what they need on the install without any.
    pub(super) fn add(&self, mods: &[&str]) -> Result<Vec<ApplyOutcome>> {
        let needs: Vec<ModConditions> = mods.iter().map(|m| self.needs(m)).collect::<Result<_>>()?;
        self.with_applied(|index, env| {
            let mut applier = self.applier(false);
            solve_on_top(&needs, env, |_, planned| planned.iter().map(|m| applier.apply_mod(index, m)).collect())
        })
    }

    /// Apply mod `m` next to those applied, in the slots recorded for it.
    pub(super) fn put_back(&self, m: &str, recorded: &ModDirectives, dry_run: bool) -> Result<ApplyOutcome> {
        self.with_applied(|index, env| {
            let open = OpenMod::open(&self.desc(m), env)?;
            let planners = open.planners(env)?;
            let planned = replay(&open, &planners, recorded, env)?;
            self.applier(dry_run).apply_mod(index, &planned)
        })
    }

    /// Run `then` on the install with the mods it has.
    fn with_applied<R>(&self, then: impl FnOnce(&GameIndex, &StackEnv) -> Result<R>) -> Result<R> {
        let (index, state) = (self.index(), load_state(&self.fk.state)?);
        let env = StackEnv::with_active(&index, &self.cat, LOCALE, state.as_ref(), &self.fk.state.join("cache"))?;
        then(&index, &env)
    }

    pub(super) fn state(&self) -> ActiveState {
        load_state(&self.fk.state).unwrap().expect("a state")
    }

    /// How mod `m` was applied.
    pub(super) fn record(&self, m: &str) -> AppliedRecord {
        read_applied_records(&self.fk.state)[&norm_path(&self.mod_path(m).to_string_lossy())].clone()
    }

    /// Take mod `m` off alone; whether that was possible.
    pub(super) fn remove(&self, m: &str) -> bool {
        let (clean, warnings) = remove_mod(&self.fk.state, &self.mod_path(m).to_string_lossy(), "").unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        clean
    }

    /// Take every mod off: the game files are stock again.
    pub(super) fn restore(&self) {
        let warnings = restore_all(&self.fk.state).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        self.assert_stock();
    }

    /// The installed WADs, Game-relative.
    pub(super) fn wads(&self) -> impl Iterator<Item = String> + '_ {
        let wads = self.stock.keys().filter(|p| p.extension().is_some_and(|e| e == "client"));
        wads.map(|p| p.strip_prefix(&self.fk.game).unwrap().to_string_lossy().replace('\\', "/"))
    }

    /// The file `hash` of the installed WAD `rel`, checked as the game does.
    pub(super) fn read(&self, rel: &str, hash: u64) -> Option<Vec<u8>> {
        let bytes = fs::read(self.fk.game.join(rel)).unwrap();
        let toc = wad::Toc::parse(&bytes).unwrap();
        let e = toc.get(hash)?;
        let chunk = chunk_of(&bytes, e);
        verify_chunk(e, chunk).unwrap_or_else(|err| panic!("{rel} {hash:016x}: {err:#}"));
        Some(decoded(e, chunk))
    }

    /// Every installed WAD that holds `hash`, with its file.
    pub(super) fn read_everywhere(&self, hash: u64) -> Vec<(String, Vec<u8>)> {
        self.wads().filter_map(|rel| self.read(&rel, hash).map(|d| (rel, d))).collect()
    }

    /// Every game file is as it was, and nothing is left of the mods.
    pub(super) fn assert_stock(&self) {
        let now = files_under(&self.fk.game);
        assert_eq!(now.keys().collect::<Vec<_>>(), self.stock.keys().collect::<Vec<_>>());
        for (p, b) in &self.stock {
            assert!(now[p] == *b, "{} is not byte-identical to stock", p.display());
        }
        assert!(!self.fk.state.join("active_state.json").exists());
        for d in ["backups", "built"] {
            assert_eq!(fs::read_dir(self.fk.state.join(d)).unwrap().count(), 0, "{d} is empty");
        }
    }
}

pub(super) fn chunk_of<'b>(wad: &'b [u8], e: &wad::TocEntry) -> &'b [u8] {
    &wad[e.off as usize..e.off as usize + e.csz as usize]
}

pub(super) fn decoded(e: &wad::TocEntry, chunk: &[u8]) -> Vec<u8> {
    if e.typ == 0 {
        chunk.to_vec()
    } else {
        zstd::stream::decode_all(chunk).unwrap()
    }
}
