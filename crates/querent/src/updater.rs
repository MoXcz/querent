//! Checks GitHub for newer releases and installs a signed one when asked.

use std::io::{Cursor, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, anyhow, bail};
use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::{App, Global, Task, Window, actions};
use serde::Deserialize;

use crate::tokio_bridge;

actions!(
    querent,
    [
        /// Ask GitHub whether a newer Querent is out.
        CheckForUpdates,
        /// Download querent-cli for this version and install it.
        InstallQuerentCli
    ]
);

const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/MoXcz/querent/releases/latest";
const RELEASE_DOWNLOAD_URL: &str = "https://github.com/MoXcz/querent/releases/download";
/// Releases are signed in CI with the matching secret key.
const PUBLIC_KEY: &str = include_str!("../minisign.pub");
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// Far above a release archive; a bigger answer is refused before it fills memory.
const MAX_DOWNLOAD_BYTES: u64 = 300 * 1024 * 1024;
const BINARY_NAME: &str = if cfg!(windows) {
    "querent.exe"
} else {
    "querent"
};

const CLI_FILE_NAME: &str = if cfg!(windows) {
    "querent-cli.exe"
} else {
    "querent-cli"
};

/// Identifies the update notification, so each step replaces the last.
struct UpdateNotice;

#[derive(Default)]
struct Updater {
    check: Option<Task<()>>,
    install: Option<Task<()>>,
    /// A second install, or a check, waits for this one to end.
    installing: bool,
}

impl Global for Updater {}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

#[derive(Debug, Clone)]
struct Update {
    version: semver::Version,
    page_url: String,
    /// Missing when the release has no signed build for this platform.
    download: Option<Download>,
}

#[derive(Debug, Clone)]
struct Download {
    archive_name: String,
    archive_url: String,
    signature_url: String,
}

/// The bare, signed querent-cli binary a release carries.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CliDownload {
    name: String,
    url: String,
    signature_url: String,
}

impl CliDownload {
    /// The release's own link, which needs no GitHub API call.
    fn for_tag(tag: &str) -> Option<Self> {
        let name = cli_asset_name(tag)?;
        let url = format!("{RELEASE_DOWNLOAD_URL}/{tag}/{name}");
        Some(Self {
            signature_url: format!("{url}.minisig"),
            url,
            name,
        })
    }
}

pub fn init(cx: &mut App) {
    cx.set_global(Updater::default());
}

/// Checks once at startup, unless turned off or running a development build.
pub fn check_on_start(window: &mut Window, cx: &mut App) {
    if cfg!(debug_assertions) || !crate::settings::get(cx).check_for_updates {
        return;
    }
    check(false, window, cx);
}

/// Looks for a newer release; `manual` also reports "up to date" and errors.
pub fn check(manual: bool, window: &mut Window, cx: &mut App) {
    if cx.global::<Updater>().installing {
        if manual {
            notify(
                window,
                cx,
                Notification::info("An update is already installing."),
            );
        }
        return;
    }
    let request = tokio_bridge::spawn(cx, async {
        let release = latest_release().await?;
        // Probing the program's folder touches the disk, so it stays off the UI thread.
        let blocked = tokio::task::spawn_blocking(|| match std::env::current_exe() {
            Ok(exe) => replace_blocker(&exe),
            Err(error) => Some(format!("Cannot find the running program: {error}")),
        })
        .await
        .context("the update check stopped")?;
        anyhow::Ok((release, blocked))
    });
    let task = window.spawn(cx, async move |cx| {
        let result = request.await.and_then(|result| result);
        cx.update(|window, cx| match result {
            Ok((release, blocked)) => match newer_update(&release) {
                Some(update) => show_available(update, blocked, window, cx),
                None if manual => notify(
                    window,
                    cx,
                    Notification::success(format!(
                        "Querent {CURRENT_VERSION} is the newest version."
                    )),
                ),
                None => {}
            },
            Err(error) => {
                tracing::warn!(%error, "update check failed");
                if manual {
                    notify(
                        window,
                        cx,
                        Notification::error(format!("Could not check for updates: {error:#}")),
                    );
                }
            }
        })
        .ok();
    });
    cx.global_mut::<Updater>().check = Some(task);
}

fn notify(window: &mut Window, cx: &mut App, note: Notification) {
    window.remove_notification::<UpdateNotice>(cx);
    window.push_notification(note.title("Update").id::<UpdateNotice>(), cx);
}

fn show_available(update: Update, blocked: Option<String>, window: &mut Window, cx: &mut App) {
    if cx.global::<Updater>().installing {
        return;
    }
    let message = format!(
        "Querent {} is available; you have {CURRENT_VERSION}. Click here for what's new.",
        update.version
    );
    let page_url = update.page_url.clone();
    let blocked = blocked.map_or(Ok(()), Err);
    let note = Notification::info(message)
        .autohide(false)
        .on_click(move |_, _, cx| cx.open_url(&page_url));
    let note = match (blocked, update.download.clone()) {
        (Ok(()), Some(download)) => note.action(move |_, _, _| {
            let update = update.clone();
            let download = download.clone();
            Button::new("install-update")
                .primary()
                .label("Update")
                .on_click(move |_, window, cx| {
                    install(update.clone(), download.clone(), window, cx);
                })
        }),
        (Err(reason), _) => note.message(format!(
            "Querent {} is available; you have {CURRENT_VERSION}. {reason} Click here to download it.",
            update.version
        )),
        (Ok(()), None) => note.message(format!(
            "Querent {} is available; you have {CURRENT_VERSION}. There is no build for this system; click here for the release.",
            update.version
        )),
    };
    notify(window, cx, note);
}

fn install(update: Update, download: Download, window: &mut Window, cx: &mut App) {
    if cx.global::<Updater>().installing {
        return;
    }
    notify(
        window,
        cx,
        Notification::info(format!("Downloading Querent {}…", update.version)).autohide(false),
    );
    let cli_path = crate::settings::get(cx).querent_cli_path.clone();
    let cli_download = CliDownload::for_tag(&format!("v{}", update.version));
    let work = tokio_bridge::spawn(cx, async move {
        let client = client(DOWNLOAD_TIMEOUT)?;
        let archive = fetch(&client, &download.archive_url).await?;
        let signature = String::from_utf8(fetch(&client, &download.signature_url).await?)
            .context("the signature is not text")?;
        let archive_name = download.archive_name.clone();
        tokio::task::spawn_blocking(move || {
            verify(&archive, &signature, &archive_name)?;
            let binary = extract(&archive, &archive_name)?;
            replace_running_binary(&binary)
        })
        .await
        .context("the install task stopped")??;
        // The app is replaced by now; a querent-cli failure only warns.
        // The Windows installer puts querent-cli beside the app without recording it.
        let cli_path = cli_path.or_else(|| {
            if !cfg!(windows) {
                return None;
            }
            let app = std::env::current_exe().ok()?;
            Some(app.parent()?.join(CLI_FILE_NAME))
        });
        let Some(cli_path) = cli_path.filter(|path| is_cli_path(path)) else {
            return Ok(None);
        };
        let cli_error = match (tokio::fs::try_exists(&cli_path).await, cli_download) {
            // Removed by the user since; not brought back.
            (Ok(false), _) => None,
            (Err(error), _) => Some(anyhow!(error).context("checking the installed querent-cli")),
            (Ok(true), Some(cli)) => install_cli_at(&cli, &cli_path).await.err(),
            (Ok(true), None) => Some(anyhow!("there is no querent-cli build for this system")),
        };
        anyhow::Ok(cli_error)
    });
    let version = update.version;
    let task = window.spawn(cx, async move |cx| {
        let result = work.await.and_then(|result| result);
        cx.update(|window, cx| {
            cx.global_mut::<Updater>().installing = false;
            let note = match result {
                Ok(None) => Notification::success(format!(
                    "Querent {version} is installed. Restart Querent to use it."
                ))
                .autohide(false),
                Ok(Some(cli_error)) => {
                    tracing::warn!(error = %cli_error, "querent-cli was not updated");
                    Notification::warning(format!(
                        "Querent {version} is installed. Restart Querent to use it. querent-cli was not updated: {cli_error:#}"
                    ))
                    .autohide(false)
                }
                Err(error) => {
                    tracing::warn!(%error, "update install failed");
                    Notification::error(format!("Could not install the update: {error:#}"))
                        .autohide(false)
                }
            };
            notify(window, cx, note);
        })
        .ok();
    });
    let updater = cx.global_mut::<Updater>();
    updater.install = Some(task);
    updater.installing = true;
}

fn client(timeout: Duration) -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .https_only(true)
        .user_agent(concat!("querent/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CHECK_TIMEOUT)
        .timeout(timeout)
        .build()
        .context("building the HTTP client")
}

async fn fetch(client: &reqwest::Client, url: &str) -> anyhow::Result<Vec<u8>> {
    let mut response = client
        .get(url)
        .send()
        .await
        .context("downloading")?
        .error_for_status()
        .context("downloading")?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.context("downloading")? {
        body.extend_from_slice(&chunk);
        if body.len() as u64 > MAX_DOWNLOAD_BYTES {
            bail!("the download is larger than any release");
        }
    }
    Ok(body)
}

async fn latest_release() -> anyhow::Result<Release> {
    let client = client(CHECK_TIMEOUT)?;
    client
        .get(LATEST_RELEASE_URL)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .context("asking GitHub for the latest release")?
        .error_for_status()
        .context("asking GitHub for the latest release")?
        .json()
        .await
        .context("reading GitHub's answer")
}

/// The release, when it is newer than this build.
fn newer_update(release: &Release) -> Option<Update> {
    let version = semver::Version::parse(release.tag_name.trim_start_matches('v')).ok()?;
    let current = semver::Version::parse(CURRENT_VERSION).ok()?;
    if version <= current {
        return None;
    }
    let download = archive_name(&release.tag_name).and_then(|archive_name| {
        let url_of = |name: &str| {
            release
                .assets
                .iter()
                .find(|asset| asset.name == name)
                .map(|asset| asset.browser_download_url.clone())
        };
        Some(Download {
            archive_url: url_of(&archive_name)?,
            signature_url: url_of(&format!("{archive_name}.minisig"))?,
            archive_name,
        })
    });
    Some(Update {
        version,
        page_url: release.html_url.clone(),
        download,
    })
}

/// The release archive for this platform, as the release workflow names it.
fn archive_name(tag: &str) -> Option<String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some(format!("querent-{tag}-x86_64-linux.tar.gz")),
        ("windows", "x86_64") => Some(format!("querent-{tag}-x86_64-windows.zip")),
        _ => None,
    }
}

/// The bare querent-cli binary for this platform, as the release workflow names it.
fn cli_asset_name(tag: &str) -> Option<String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some(format!("querent-cli-{tag}-x86_64-linux")),
        ("windows", "x86_64") => Some(format!("querent-cli-{tag}-x86_64-windows.exe")),
        _ => None,
    }
}

/// `~/.local/bin` on Linux and `%LOCALAPPDATA%\Programs\Querent` on Windows.
fn cli_install_path() -> Option<PathBuf> {
    if cfg!(windows) {
        let local = std::env::var_os("LOCALAPPDATA")?;
        return Some(
            PathBuf::from(local)
                .join("Programs")
                .join("Querent")
                .join("querent-cli.exe"),
        );
    }
    directories::BaseDirs::new()
        .and_then(|directories| directories.executable_dir().map(Path::to_path_buf))
        .map(|directory| directory.join("querent-cli"))
}

/// `settings.toml` can be edited by hand; an update only ever writes over a querent-cli.
fn is_cli_path(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == "querent-cli" || name == "querent-cli.exe")
}

fn is_on_path(directory: &Path) -> bool {
    let same = |entry: &Path| {
        if cfg!(windows) {
            let normalize = |path: &Path| {
                path.to_string_lossy()
                    .trim_end_matches(['\\', '/'])
                    .to_lowercase()
            };
            normalize(entry) == normalize(directory)
        } else {
            entry == directory
        }
    };
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|entry| same(&entry)))
}

/// Downloads querent-cli for this version, checks its signature and installs it.
pub fn install_cli(window: &mut Window, cx: &mut App) {
    if cx.global::<Updater>().installing {
        notify(
            window,
            cx,
            Notification::info("An update is already installing."),
        );
        return;
    }
    let tag = format!("v{CURRENT_VERSION}");
    let (Some(download), Some(target)) = (CliDownload::for_tag(&tag), cli_install_path()) else {
        notify(
            window,
            cx,
            Notification::error("There is no querent-cli build for this system."),
        );
        return;
    };
    notify(
        window,
        cx,
        Notification::info(format!("Downloading querent-cli {CURRENT_VERSION}…")).autohide(false),
    );
    let work = tokio_bridge::spawn(cx, {
        let target = target.clone();
        async move { install_cli_at(&download, &target).await }
    });
    let task = window.spawn(cx, async move |cx| {
        let result = work.await.and_then(|result| result);
        cx.update(|window, cx| {
            cx.global_mut::<Updater>().installing = false;
            let note = match result {
                Ok(()) => {
                    crate::settings::update(cx, |settings| {
                        settings.querent_cli_path = Some(target.clone());
                    });
                    let directory = target.parent().unwrap_or(&target);
                    let path_note = if is_on_path(directory) {
                        String::new()
                    } else {
                        format!(" Add {} to PATH to run it by name.", directory.display())
                    };
                    Notification::success(format!(
                        "querent-cli {CURRENT_VERSION} is installed at {}. Querent updates it with itself.{path_note}",
                        target.display()
                    ))
                    .autohide(false)
                }
                Err(error) => {
                    tracing::warn!(%error, "querent-cli install failed");
                    Notification::error(format!("Could not install querent-cli: {error:#}"))
                        .autohide(false)
                }
            };
            notify(window, cx, note);
        })
        .ok();
    });
    let updater = cx.global_mut::<Updater>();
    updater.install = Some(task);
    updater.installing = true;
}

async fn install_cli_at(download: &CliDownload, target: &Path) -> anyhow::Result<()> {
    let client = client(DOWNLOAD_TIMEOUT)?;
    let binary = fetch(&client, &download.url)
        .await
        .with_context(|| format!("this version may have no {} download", download.name))?;
    let signature = String::from_utf8(fetch(&client, &download.signature_url).await?)
        .context("the signature is not text")?;
    let name = download.name.clone();
    let target = target.to_path_buf();
    tokio::task::spawn_blocking(move || {
        verify(&binary, &signature, &name)?;
        let directory = target.parent().context("finding querent-cli's folder")?;
        std::fs::create_dir_all(directory)
            .with_context(|| format!("creating {}", directory.display()))?;
        replace_file(&target, &binary)
    })
    .await
    .context("the install task stopped")?
}

/// The trusted comment must name this archive, so another signed release is refused.
fn verify(archive: &[u8], signature: &str, archive_name: &str) -> anyhow::Result<()> {
    verify_with(PUBLIC_KEY, archive, signature, archive_name)
}

fn verify_with(
    public_key: &str,
    archive: &[u8],
    signature: &str,
    archive_name: &str,
) -> anyhow::Result<()> {
    let key = minisign_verify::PublicKey::decode(public_key).context("reading the public key")?;
    let signature =
        minisign_verify::Signature::decode(signature).context("reading the signature")?;
    key.verify(archive, &signature, false)
        .context("the download's signature does not match")?;
    if signature.trusted_comment() != archive_name {
        bail!("the signature is for another file");
    }
    Ok(())
}

/// The `querent` binary inside a release `.tar.gz` or `.zip`.
fn extract(archive: &[u8], archive_name: &str) -> anyhow::Result<Vec<u8>> {
    let is_binary = |path: &Path| path.file_name().is_some_and(|name| name == BINARY_NAME);
    let mut binary = Vec::new();
    let is_zip = Path::new(archive_name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"));
    if is_zip {
        let mut zip = zip::ZipArchive::new(Cursor::new(archive)).context("opening the zip")?;
        for index in 0..zip.len() {
            let entry = zip.by_index(index).context("reading the zip")?;
            if entry.is_file() && entry.enclosed_name().is_some_and(|path| is_binary(&path)) {
                entry
                    .take(MAX_DOWNLOAD_BYTES)
                    .read_to_end(&mut binary)
                    .context("unpacking")?;
                break;
            }
        }
    } else {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        for entry in tar.entries().context("opening the archive")? {
            let entry = entry.context("reading the archive")?;
            if entry.header().entry_type().is_file()
                && entry.path().is_ok_and(|path| is_binary(&path))
            {
                entry
                    .take(MAX_DOWNLOAD_BYTES)
                    .read_to_end(&mut binary)
                    .context("unpacking")?;
                break;
            }
        }
    }
    if binary.is_empty() {
        return Err(anyhow!("the download has no {BINARY_NAME}"));
    }
    Ok(binary)
}

/// Why this copy cannot replace itself, if it cannot.
fn replace_blocker(exe: &Path) -> Option<String> {
    let parts: Vec<Component<'_>> = exe.components().collect();
    let is = |component: &Component<'_>, name: &str| *component == Component::Normal(name.as_ref());
    if parts.iter().any(|part| is(part, ".cargo")) {
        return Some("This copy was installed with cargo; run `cargo install` again.".to_owned());
    }
    let built_here = parts
        .windows(2)
        .any(|pair| is(&pair[0], "target") && (is(&pair[1], "release") || is(&pair[1], "debug")));
    if built_here {
        return Some("This is a development build.".to_owned());
    }
    let directory = exe.parent()?;
    match create_new_file(directory, "check") {
        Ok((probe, _)) => {
            if let Err(error) = std::fs::remove_file(&probe) {
                tracing::debug!(%error, "could not remove the update probe file");
            }
            None
        }
        Err(_) => Some(format!(
            "Querent cannot write to {}, so it cannot update itself.",
            directory.display()
        )),
    }
}

/// A new file in `directory` that did not exist before, so nothing another
/// user placed there (such as a symlink) is written through.
fn create_new_file(
    directory: &Path,
    purpose: &str,
) -> std::io::Result<(std::path::PathBuf, std::fs::File)> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let path = directory.join(format!(
        ".querent-update-{purpose}-{}-{stamp}{}",
        std::process::id(),
        std::env::consts::EXE_SUFFIX
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o755);
    }
    let file = options.open(&path)?;
    Ok((path, file))
}

fn replace_running_binary(binary: &[u8]) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("finding the running program")?;
    let directory = exe.parent().context("finding the program's folder")?;
    let (staged, mut file) = create_new_file(directory, "new").context("saving the new version")?;
    let written = file
        .write_all(binary)
        .and_then(|()| file.sync_all())
        .context("saving the new version");
    drop(file);
    let replaced =
        written.and_then(|()| self_replace::self_replace(&staged).context("replacing the program"));
    if let Err(error) = std::fs::remove_file(&staged) {
        tracing::debug!(%error, "could not remove the staged update");
    }
    replaced
}

/// Renames over `target`, so a running `querent-cli` keeps its old copy until it ends.
fn replace_file(target: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let directory = target.parent().context("finding querent-cli's folder")?;
    let (staged, mut file) =
        create_new_file(directory, "cli").context("saving the new querent-cli")?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .context("saving the new querent-cli");
    drop(file);
    let replaced =
        written.and_then(|()| rename_over(&staged, target).context("replacing querent-cli"));
    if replaced.is_err()
        && let Err(error) = std::fs::remove_file(&staged)
    {
        tracing::debug!(%error, "could not remove the staged querent-cli");
    }
    replaced
}

#[cfg(not(windows))]
fn rename_over(staged: &Path, target: &Path) -> std::io::Result<()> {
    std::fs::rename(staged, target)
}

/// Windows cannot rename over a running program, only rename it away first.
#[cfg(windows)]
fn rename_over(staged: &Path, target: &Path) -> std::io::Result<()> {
    if std::fs::rename(staged, target).is_ok() {
        return Ok(());
    }
    let mut old = target.as_os_str().to_owned();
    old.push(".old");
    let old = std::path::PathBuf::from(old);
    if let Err(error) = std::fs::remove_file(&old) {
        tracing::debug!(%error, "no older querent-cli to remove");
    }
    std::fs::rename(target, &old)?;
    if let Err(error) = std::fs::rename(staged, target) {
        if let Err(rollback) = std::fs::rename(&old, target) {
            tracing::warn!(error = %rollback, "could not put the old querent-cli back");
        }
        return Err(error);
    }
    if let Err(error) = std::fs::remove_file(&old) {
        tracing::debug!(%error, "the old querent-cli is still running; left for the next update");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, assets: &[&str]) -> Release {
        Release {
            tag_name: tag.to_owned(),
            html_url: "https://example.com/release".to_owned(),
            assets: assets
                .iter()
                .map(|name| Asset {
                    name: (*name).to_owned(),
                    browser_download_url: format!("https://example.com/{name}"),
                })
                .collect(),
        }
    }

    #[test]
    fn offers_only_newer_releases() {
        assert!(newer_update(&release(&format!("v{CURRENT_VERSION}"), &[])).is_none());
        assert!(newer_update(&release("v0.0.1", &[])).is_none());
        assert!(newer_update(&release("not-a-version", &[])).is_none());
        let update = newer_update(&release("v999.0.0", &[])).unwrap();
        assert_eq!(update.version, semver::Version::new(999, 0, 0));
        assert!(update.download.is_none(), "no assets, nothing to download");
    }

    #[test]
    fn links_querent_cli_by_tag() {
        let Some(download) = CliDownload::for_tag("v1.2.3") else {
            return;
        };
        assert_eq!(
            download.url,
            format!("{RELEASE_DOWNLOAD_URL}/v1.2.3/{}", download.name)
        );
        assert!(download.name.starts_with("querent-cli-v1.2.3-x86_64-"));
        assert_eq!(download.signature_url, format!("{}.minisig", download.url));
        assert!(is_cli_path(Path::new("/home/me/.local/bin/querent-cli")));
        assert!(!is_cli_path(Path::new("/home/me/.bashrc")));
    }

    #[test]
    fn picks_this_platforms_archive_and_signature() {
        let Some(name) = archive_name("v999.0.0") else {
            return;
        };
        let signature = format!("{name}.minisig");
        let update = newer_update(&release("v999.0.0", &[&name, &signature])).unwrap();
        let download = update.download.unwrap();
        assert_eq!(download.archive_name, name);
        assert!(download.signature_url.ends_with(".minisig"));
        assert!(
            newer_update(&release("v999.0.0", &[&name]))
                .unwrap()
                .download
                .is_none()
        );
    }

    /// A throwaway key, not the release key, with a signature made by
    /// `rsign sign -W -t querent-test.tar.gz` over the bytes `hello\n`.
    const TEST_KEY: &str = "untrusted comment: minisign public key: 38D120078C532C8C\nRWSMLFOMByDROPtj0lXMmo/wdc2efXjrYmfb8i83jQvJ1IwvF9plXvJZ\n";
    const TEST_SIGNATURE: &str = "untrusted comment: signature from rsign secret key\nRUSMLFOMByDROCvf9zfwiUM9h5kJyjacLMLX9VuJEnwQ42pmsvzf8ZwG2uCrxxlk8OZVSwFBHF2VEA1hnnqxzcnf6L15Wb72sAg=\ntrusted comment: querent-test.tar.gz\nfR9zdSHPufbIhXmgck3uyODgGppHkhAfmwQU3QpptL34OAW1xl5lWf2rFzPulX/ElhBY713xZd8V56n/Kf3KBA==\n";

    #[test]
    fn the_built_in_key_parses() {
        assert!(minisign_verify::PublicKey::decode(PUBLIC_KEY).is_ok());
    }

    #[test]
    fn checks_the_signature_and_file_name() {
        let name = "querent-test.tar.gz";
        assert!(verify_with(TEST_KEY, b"hello\n", TEST_SIGNATURE, name).is_ok());
        assert!(verify_with(TEST_KEY, b"tampered\n", TEST_SIGNATURE, name).is_err());
        assert!(verify_with(TEST_KEY, b"hello\n", TEST_SIGNATURE, "other.tar.gz").is_err());
        assert!(verify_with(TEST_KEY, b"hello\n", "garbage", name).is_err());
        // The release key did not make this signature.
        assert!(verify(b"hello\n", TEST_SIGNATURE, name).is_err());
    }

    #[test]
    fn extracts_the_binary_from_both_archive_kinds() {
        let mut tar_bytes = Vec::new();
        {
            let encoder =
                flate2::write::GzEncoder::new(&mut tar_bytes, flate2::Compression::fast());
            let mut builder = tar::Builder::new(encoder);
            for (path, body) in [("q/README.md", &b"readme"[..]), ("q/querent", b"elf")] {
                let mut header = tar::Header::new_gnu();
                header.set_size(body.len() as u64);
                header.set_cksum();
                builder.append_data(&mut header, path, body).unwrap();
            }
            builder.into_inner().unwrap().finish().unwrap();
        }
        let mut zip_bytes = Vec::new();
        {
            let mut writer = zip::ZipWriter::new(Cursor::new(&mut zip_bytes));
            writer
                .start_file("q/querent.exe", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"exe").unwrap();
            writer.finish().unwrap();
        }
        let expected: &[u8] = if cfg!(windows) { b"exe" } else { b"elf" };
        let (archive, name) = if cfg!(windows) {
            (&zip_bytes, "a.zip")
        } else {
            (&tar_bytes, "a.tar.gz")
        };
        assert_eq!(extract(archive, name).unwrap(), expected);
        // The other kind holds the other platform's name, so it is not found.
        let (other, other_name) = if cfg!(windows) {
            (&tar_bytes, "a.tar.gz")
        } else {
            (&zip_bytes, "a.zip")
        };
        assert!(extract(other, other_name).is_err());
    }

    #[test]
    fn replaces_a_file_by_rename() {
        let directory =
            std::env::temp_dir().join(format!("querent_update_cli_{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let target = directory.join("querent-cli");
        std::fs::write(&target, b"old").unwrap();
        replace_file(&target, b"new").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new");
        let left: Vec<_> = std::fs::read_dir(&directory).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "no staged file is left behind");
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn cargo_and_development_builds_do_not_replace_themselves() {
        assert!(replace_blocker(Path::new("/home/me/.cargo/bin/querent")).is_some());
        assert!(replace_blocker(Path::new("/src/querent/target/release/querent")).is_some());
        let elsewhere = std::env::temp_dir().join("target").join("querent");
        assert_ne!(
            replace_blocker(&elsewhere).as_deref(),
            Some("This is a development build.")
        );
    }
}
