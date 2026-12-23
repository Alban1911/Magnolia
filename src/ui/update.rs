//! New versions of Magnolia: found in its releases on GitHub, installed by their setup.
//!
//! The setup is only run when the publisher of this Magnolia signed it, and once Magnolia is closed. A copy
//! that no setup installed, or that is not signed, only tells where the new version is.

use super::signature::signer;
use super::state::SharedApp;
use crate::log;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

const REPO: &str = "Alban1911/Magnolia";
const API: &str = "https://api.github.com/repos";
const LOOK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// Without the network.
const TRY_AGAIN_AFTER: Duration = Duration::from_secs(15 * 60);
const MAX_SETUP_BYTES: u64 = 200 << 20;

/// A newer version than this one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(super) struct Release {
    pub(super) version: String,
    /// Whether it can be installed from here.
    pub(super) can_install: bool,
    #[serde(skip)]
    tag: String,
    /// The address of its setup.
    #[serde(skip)]
    setup: Option<String>,
}

impl Release {
    /// Its page on GitHub.
    pub(super) fn page(&self) -> String {
        format!("https://github.com/{REPO}/releases/tag/{}", self.tag)
    }
}

/// A setup that may be run. Nobody can change its file as long as this is open.
pub(super) struct Setup {
    path: PathBuf,
    _file: File,
}

/// `1.2.3` or `v1.2.3` as numbers.
fn version(tag: &str) -> Option<[u32; 3]> {
    let parts: Vec<u32> =
        tag.strip_prefix('v').unwrap_or(tag).split('.').map(|n| n.parse().ok()).collect::<Option<_>>()?;
    parts.try_into().ok()
}

/// The release in GitHub's `answer`, when it is newer than the version `current`.
pub(super) fn newer(answer: &Value, current: &str) -> Option<Release> {
    let tag = answer.get("tag_name")?.as_str()?;
    let found = version(tag)?;
    if found <= version(current)? {
        return None;
    }
    let version = found.map(|n| n.to_string()).join(".");
    let name = format!("Magnolia_Setup_{version}.exe");
    let setup = answer.get("assets").and_then(Value::as_array).into_iter().flatten().find_map(|asset| {
        let url = asset.get("browser_download_url")?.as_str()?;
        (asset.get("name")?.as_str()? == name).then(|| url.to_string())
    });
    Some(Release { version, can_install: false, tag: tag.to_string(), setup })
}

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout_read(Duration::from_secs(30))
            .user_agent(concat!("Magnolia/", env!("CARGO_PKG_VERSION")))
            .build()
    })
}

/// Who signed this Magnolia, if a setup installed it.
fn publisher() -> Option<&'static str> {
    static PUBLISHER: OnceLock<Option<String>> = OnceLock::new();
    let find = || {
        let exe = std::env::current_exe().ok()?;
        exe.with_file_name("unins000.exe").is_file().then(|| signer(&exe, false))?
    };
    PUBLISHER.get_or_init(find).as_deref()
}

fn folder(app: &SharedApp) -> PathBuf {
    app.state_dir.join("cache").join("update")
}

/// Look for a new version now and then, for as long as the app runs.
pub(super) fn watch(app: &SharedApp) {
    // The setup that brought this version. If it is not quite done, it goes at the next start.
    let _ = fs::remove_dir_all(folder(app));
    let mut failed = false;
    loop {
        let answer = agent().get(&format!("{API}/{REPO}/releases/latest")).call().map_err(anyhow::Error::from);
        match answer.and_then(|a| Ok(serde_json::from_str::<Value>(&a.into_string()?)?)) {
            Ok(answer) => {
                failed = false;
                if let Some(mut release) = newer(&answer, env!("CARGO_PKG_VERSION")) {
                    release.can_install = release.setup.is_some() && publisher().is_some();
                    let mut known = app.update.lock().unwrap();
                    if known.as_ref() != Some(&release) {
                        log::info(format!("Magnolia {} is out", release.version));
                        *known = Some(release);
                    }
                }
            }
            Err(e) => {
                if !std::mem::replace(&mut failed, true) {
                    log::warn(format!("can't look for a new version: {e:#}"));
                }
            }
        }
        thread::sleep(if failed { TRY_AGAIN_AFTER } else { LOOK_EVERY });
    }
}

/// Download the setup of the new version. It runs once the app is closed ([`run_setup`]).
pub(super) fn prepare(app: &SharedApp) -> Result<()> {
    let release = app.update.lock().unwrap().clone().context("there is no new version")?;
    let (Some(url), Some(publisher)) = (&release.setup, publisher()) else {
        bail!("this copy of Magnolia can't update itself: download the new version from its page");
    };
    let setup = download(url, &folder(app), publisher).with_context(|| {
        format!("Magnolia {} could not be installed. You can download it from its page instead", release.version)
    })?;
    log::info(format!("Magnolia {} is downloaded", release.version));
    *app.setup.lock().unwrap() = Some(setup);
    Ok(())
}

/// The setup at `url`, saved in `folder`, when `publisher` signed it.
pub(super) fn download(url: &str, folder: &Path, publisher: &str) -> Result<Setup> {
    fs::create_dir_all(folder)?;
    let path = folder.join("Magnolia_Setup.exe");
    let answer = agent().get(url).call()?;
    let expected: Option<u64> = answer.header("Content-Length").and_then(|n| n.parse().ok());
    let written = io::copy(&mut answer.into_reader().take(MAX_SETUP_BYTES), &mut File::create(&path)?)?;
    if expected.is_some_and(|n| n != written) {
        bail!("the download stopped early");
    }
    open_signed(path, publisher)
}

/// The setup `path`, which stays as it is from here on, when `publisher` signed it.
pub(super) fn open_signed(path: PathBuf, publisher: &str) -> Result<Setup> {
    const FILE_SHARE_READ: u32 = 1;
    let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path)?;
    match signer(&path, true) {
        Some(name) if name == publisher => Ok(Setup { path, _file: file }),
        Some(name) => bail!("the setup is signed by {name}, not by {publisher}"),
        None => bail!("the signature of the setup is missing or not valid"),
    }
}

/// Run the setup that waits for the app to close, if there is one. It waits for the end of this process, and
/// starts the new version when it is done (`installer.iss`).
pub(super) fn run_setup(app: &SharedApp) {
    let Some(setup) = app.setup.lock().unwrap().take() else { return };
    // Not every program understands a path that starts with `\\?\`.
    let path = setup.path.to_string_lossy();
    match Command::new(path.trim_start_matches(r"\\?\")).args(["/SILENT", "/NORESTART", "/UPDATE=1"]).spawn() {
        Ok(_) => log::info("installing the new version"),
        Err(e) => log::error(format!("the setup of the new version does not start: {e}")),
    }
}
