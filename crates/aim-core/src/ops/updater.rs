use crate::appimage::compute_sha256;
use crate::error::{AimError, Result};
use crate::model::{
    APP_VERSION, AppRecord, ProgressEvent, ProgressStage, UpdateCandidate, UpdateStatus,
};
use crate::paths::AppPaths;
use semver::Prerelease;
use serde::Deserialize;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tracing::{debug, warn};

const STALE_DOWNLOAD_AGE: Duration = Duration::from_secs(60 * 60);

/// Parsed update source specification (either from `.upd_info` or manual `owner/repo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubReleaseSource {
    pub owner: String,
    pub repo: String,
    pub asset_pattern: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: Option<String>,
    body: Option<String>,
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    size: Option<u64>,
    digest: Option<String>,
}

/// Parses either AppImage `.upd_info` (`gh-releases-zsync|owner|repo|latest|*x86_64.AppImage.zsync`)
/// or a direct GitHub specifier (`owner/repo` or `https://github.com/owner/repo`).
#[must_use]
pub fn parse_github_update_source(
    update_info: Option<&str>,
    custom_repo: Option<&str>,
) -> Option<GitHubReleaseSource> {
    if let Some(custom) = custom_repo.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(src) = validate_update_repo(custom)
    {
        return Some(src);
    }

    let info = update_info?.trim();
    if let Some(rest) = info.strip_prefix("gh-releases-zsync|") {
        let parts: Vec<&str> = rest.split('|').collect();
        if parts.len() >= 4 {
            let owner = parts[0].trim();
            let repo = parts[1].trim();
            let raw_pattern = parts[3].trim();
            let pattern = raw_pattern
                .strip_suffix(".zsync")
                .unwrap_or(raw_pattern)
                .to_owned();
            if is_valid_owner(owner) && is_valid_repo(repo) {
                return Some(GitHubReleaseSource {
                    owner: owner.to_owned(),
                    repo: repo.to_owned(),
                    asset_pattern: if pattern.is_empty() {
                        None
                    } else {
                        Some(pattern)
                    },
                });
            }
        }
    }
    None
}

/// Parses a user-entered GitHub repository: `owner/repo` or a `github.com` URL.
pub fn validate_update_repo(raw: &str) -> Result<GitHubReleaseSource> {
    let invalid = || {
        AimError::Operation(format!(
            "invalid update repository '{}': expected 'owner/repo' or 'https://github.com/owner/repo'",
            raw.trim()
        ))
    };
    let trimmed = raw.trim().trim_end_matches('/');
    let url_path = ["https://", "http://", ""]
        .iter()
        .filter_map(|scheme| trimmed.strip_prefix(scheme))
        .find_map(|rest| {
            rest.strip_prefix("github.com/")
                .or_else(|| rest.strip_prefix("www.github.com/"))
        });

    let mut parts = url_path.unwrap_or(trimmed).split('/');
    let owner = parts.next().unwrap_or_default();
    let repo = parts.next().unwrap_or_default();
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    // Copied URLs often continue with `/releases`, but `a/b/c` is not a repository.
    if (url_path.is_none() && parts.next().is_some())
        || !is_valid_owner(owner)
        || !is_valid_repo(repo)
    {
        return Err(invalid());
    }
    Ok(GitHubReleaseSource {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        asset_pattern: None,
    })
}

fn is_valid_owner(owner: &str) -> bool {
    (1..=39).contains(&owner.len())
        && !owner.starts_with('-')
        && owner
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn is_valid_repo(repo: &str) -> bool {
    (1..=100).contains(&repo.len())
        && !matches!(repo, "." | "..")
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Checks GitHub Releases for a newer version of `app`.
///
/// Fails when the custom repository is invalid, the request fails, or the installed version
/// cannot be compared with the release.
pub async fn check_app_update(app: &AppRecord) -> Result<UpdateStatus> {
    let custom_repo = app
        .custom_update_repo
        .as_deref()
        .filter(|s| !s.trim().is_empty());
    if let Some(custom) = custom_repo {
        validate_update_repo(custom)?;
    }
    let Some(source) = parse_github_update_source(app.update_info.as_deref(), custom_repo) else {
        return Ok(UpdateStatus::NoSource);
    };

    let url = format!(
        "https://api.github.com/repos/{}/{}/releases/latest",
        source.owner, source.repo
    );
    debug!("Checking GitHub release for '{}': {url}", app.name);

    let client = build_http_client()?;
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| AimError::Network(e.to_string()))?;

    if !resp.status().is_success() {
        return Err(AimError::Network(format!(
            "GitHub API returned {} for {}/{}",
            resp.status(),
            source.owner,
            source.repo
        )));
    }

    let release: GitHubRelease = resp
        .json()
        .await
        .map_err(|e| AimError::Network(format!("invalid GitHub release JSON: {e}")))?;

    evaluate_release(app, release, source.asset_pattern.as_deref())
}

/// Decides whether `release` is an update for `app`.
fn evaluate_release(
    app: &AppRecord,
    release: GitHubRelease,
    asset_pattern: Option<&str>,
) -> Result<UpdateStatus> {
    let latest = ParsedVersion::find_in(&release.tag_name);
    let ordering = ParsedVersion::find_in(&app.version)
        .zip(latest.as_ref())
        .map(|(current, (_, latest))| current.1.cmp(latest));
    if matches!(ordering, Some(Ordering::Equal | Ordering::Greater)) {
        return Ok(UpdateStatus::UpToDate);
    }

    let asset = pick_best_appimage_asset(&release.assets, asset_pattern, std::env::consts::ARCH)
        .ok_or_else(|| {
            AimError::Network(format!(
                "release {} has no matching .AppImage asset for {}",
                release.tag_name,
                std::env::consts::ARCH
            ))
        })?;
    let expected_sha256 = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .map(ToOwned::to_owned);

    // The checksum settles what version strings cannot: apps that forget to bump their embedded
    // version, or that have none at all.
    match (&expected_sha256, &app.source_sha256) {
        (Some(remote), Some(local)) if remote.eq_ignore_ascii_case(local) => {
            return Ok(UpdateStatus::UpToDate);
        }
        (Some(_), Some(_)) => {}
        _ if ordering.is_none() => {
            return Err(AimError::Operation(format!(
                "cannot compare installed version '{}' with release '{}'",
                app.version, release.tag_name
            )));
        }
        _ => {}
    }

    Ok(UpdateStatus::Available(UpdateCandidate {
        app_id: app.id,
        app_name: app.name.clone(),
        current_version: app.version.clone(),
        latest_version: latest
            .map_or(release.tag_name.as_str(), |(text, _)| text)
            .to_owned(),
        download_url: asset.browser_download_url.clone(),
        asset_name: asset.name.clone(),
        asset_size: asset.size,
        release_url: release.html_url,
        release_notes: release.body,
        expected_sha256,
    }))
}

/// Deletes partial downloads whose process ended before it could clean up.
///
/// A running download writes to its file all the time and gives up after a minute without data,
/// so an hour without changes means that nobody is using the file any more.
pub fn remove_stale_downloads(paths: &AppPaths) {
    for entry in std::fs::read_dir(paths.downloads_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let is_stale = entry.file_name().to_string_lossy().starts_with(".tmp")
            && entry.metadata().is_ok_and(|meta| {
                meta.is_file()
                    && meta
                        .modified()
                        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age > STALE_DOWNLOAD_AGE))
            });
        if is_stale && let Err(e) = std::fs::remove_file(entry.path()) {
            warn!("Could not remove {}: {e}", entry.path().display());
        }
    }
}

/// Streams a release `.AppImage` to `dest_dir` with live progress and optional SHA-256 verification.
///
/// The file appears under its final name only when it is complete and verified. A failed or
/// cancelled download leaves nothing behind.
pub async fn download_update_asset<F>(
    candidate: &UpdateCandidate,
    dest_dir: &Path,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(ProgressEvent),
{
    tokio::fs::create_dir_all(dest_dir).await?;
    let safe_name = Path::new(&candidate.asset_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("update.AppImage");
    let dest_path = dest_dir.join(safe_name);

    let client = build_http_client()?;
    let mut resp = client
        .get(&candidate.download_url)
        .send()
        .await
        .map_err(|e| AimError::Network(e.to_string()))?;

    if !resp.status().is_success() {
        return Err(AimError::Network(format!(
            "download failed with HTTP {}",
            resp.status()
        )));
    }

    let total = resp.content_length().or(candidate.asset_size).unwrap_or(0);
    let partial = tempfile::NamedTempFile::new_in(dest_dir)?;
    let mut file = tokio::fs::File::from_std(partial.reopen()?);
    let mut downloaded = 0u64;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| AimError::Network(e.to_string()))?
    {
        file.write_all(&chunk).await?;
        downloaded += chunk.len() as u64;
        #[allow(clippy::cast_precision_loss)]
        let fraction = if total > 0 {
            (downloaded as f64 / total as f64).min(1.0)
        } else {
            0.0
        };
        on_progress(ProgressEvent {
            stage: ProgressStage::Download,
            fraction,
            message: format!("Downloading {}…", candidate.asset_name),
        });
    }
    file.flush().await?;
    drop(file);

    if let Some(expected) = &candidate.expected_sha256 {
        let actual = compute_sha256(partial.path())?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(AimError::IntegrityMismatch {
                expected: expected.clone(),
                actual,
            });
        }
    }

    partial
        .persist(&dest_path)
        .map_err(|e| AimError::Io(e.error))?;
    Ok(dest_path)
}

fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(format!("AppImageManager/{APP_VERSION}"))
        // No total timeout: it would abort large downloads on slow connections.
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| AimError::Network(e.to_string()))
}

fn pick_best_appimage_asset<'a>(
    assets: &'a [GitHubAsset],
    pattern: Option<&str>,
    host_arch: &str,
) -> Option<&'a GitHubAsset> {
    let candidates: Vec<(&GitHubAsset, AssetArch)> = assets
        .iter()
        .filter(|a| a.name.to_ascii_lowercase().ends_with(".appimage"))
        .map(|a| (a, classify_asset_arch(&a.name, host_arch)))
        .filter(|(_, arch)| *arch != AssetArch::Foreign)
        .collect();

    // Prefer the glob from `.upd_info`, then an explicit mention of our architecture.
    let by_pattern = pattern.and_then(|pat| {
        candidates
            .iter()
            .find(|(asset, _)| simple_glob_match(pat, &asset.name))
    });
    by_pattern
        .or_else(|| {
            candidates
                .iter()
                .find(|(_, arch)| *arch == AssetArch::Native)
        })
        .or(match candidates.as_slice() {
            [only] => Some(only),
            _ => None,
        })
        .map(|(asset, _)| *asset)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssetArch {
    Native,
    Foreign,
    Unspecified,
}

fn classify_asset_arch(file_name: &str, host_arch: &str) -> AssetArch {
    /// Spellings of each architecture, as whole words of a normalised file name.
    const SPELLINGS: &[(&str, &[&str])] = &[
        ("x86_64", &["x8664", "amd64", "x64"]),
        ("aarch64", &["aarch64", "arm64", "armv8"]),
        (
            "arm",
            &["arm", "armhf", "armv7", "armv7l", "armv6", "armv6l"],
        ),
        ("x86", &["x86", "i386", "i486", "i586", "i686", "ia32"]),
        ("riscv64", &["riscv64"]),
        ("powerpc64", &["ppc64", "ppc64le"]),
        ("loongarch64", &["loongarch64", "loong64"]),
        ("s390x", &["s390x"]),
    ];
    let normalised = file_name
        .to_ascii_lowercase()
        .replace("x86_64", "x8664")
        .replace("x86-64", "x8664");
    let mut found = AssetArch::Unspecified;
    for word in normalised.split(|c: char| !c.is_ascii_alphanumeric()) {
        for (arch, spellings) in SPELLINGS {
            if spellings.contains(&word) {
                if *arch == host_arch {
                    return AssetArch::Native;
                }
                found = AssetArch::Foreign;
            }
        }
    }
    found
}

/// Whether `candidate` is a newer version than `current`.
///
/// Returns `false` when either string contains no recognisable version number.
#[must_use]
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (
        ParsedVersion::find_in(current),
        ParsedVersion::find_in(candidate),
    ) {
        (Some((_, current)), Some((_, candidate))) => candidate > current,
        _ => false,
    }
}

/// A version number found inside free-form text such as `release-1.0.0` or `app-v2.1.3-beta.1`.
#[derive(Debug, PartialEq, Eq)]
struct ParsedVersion {
    /// Numeric components without trailing zeros, so `1.8` equals `1.8.0`.
    numbers: Vec<u64>,
    pre_release: Prerelease,
}

impl ParsedVersion {
    /// Finds the version in `raw`, returning its text along with the parsed value.
    fn find_in(raw: &str) -> Option<(&str, Self)> {
        let starts: Vec<usize> = raw
            .char_indices()
            .filter(|&(i, c)| c.is_ascii_digit() && Self::can_start_at(&raw[..i]))
            .map(|(i, _)| i)
            .collect();
        // Prefer a dotted number, so `linux64-1.2.0` is not read as version 64.
        starts
            .iter()
            .find_map(|&i| Self::parse_prefix(&raw[i..], 2))
            .or_else(|| {
                starts
                    .iter()
                    .find_map(|&i| Self::parse_prefix(&raw[i..], 1))
            })
    }

    /// A version starts after a separator, optionally followed by `v`.
    fn can_start_at(before: &str) -> bool {
        let before = before.strip_suffix(['v', 'V']).unwrap_or(before);
        !before.ends_with(|c: char| c.is_alphanumeric() || c == '.')
    }

    fn parse_prefix(text: &str, min_components: usize) -> Option<(&str, Self)> {
        let end = text
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(text.len());
        let digits = text[..end].trim_end_matches('.');
        let mut numbers = digits
            .split('.')
            .map(str::parse)
            .collect::<std::result::Result<Vec<u64>, _>>()
            .ok()?;
        if numbers.len() < min_components {
            return None;
        }
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        let suffix = Self::pre_release_suffix(&text[digits.len()..]);
        let version = Self {
            numbers,
            pre_release: Prerelease::new(suffix.trim_start_matches(['-', '.', '_', '~']))
                .unwrap_or(Prerelease::EMPTY),
        };
        Some((&text[..digits.len() + suffix.len()], version))
    }

    /// Returns the part of `rest` that marks a pre-release. Other suffixes, such as
    /// `-x86_64` or `-linux`, say nothing about the version.
    fn pre_release_suffix(rest: &str) -> &str {
        const MARKERS: &[&str] = &[
            "alpha", "beta", "canary", "dev", "insider", "nightly", "pre", "rc", "snapshot",
        ];
        let label = rest.trim_start_matches(['-', '.', '_', '~']);
        let lower = label.to_ascii_lowercase();
        let numeric = rest.starts_with('-')
            && !label.is_empty()
            && label.chars().all(|c| c.is_ascii_digit() || c == '.');
        if !numeric && !MARKERS.iter().any(|m| lower.starts_with(m)) {
            return "";
        }
        let separator = rest.len() - label.len();
        let len = label
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '.')
            .unwrap_or(label.len());
        &rest[..separator + len]
    }
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| self.pre_release.cmp(&other.pre_release))
    }
}

impl PartialOrd for ParsedVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn simple_glob_match(pattern: &str, text: &str) -> bool {
    let pat_parts: Vec<&str> = pattern.split('*').collect();
    if pat_parts.len() == 1 {
        return pattern.eq_ignore_ascii_case(text);
    }
    let lower_text = text.to_ascii_lowercase();
    let mut rest = lower_text.as_str();
    for (idx, part) in pat_parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        let lower_part = part.to_ascii_lowercase();
        if idx == 0 {
            if let Some(after) = rest.strip_prefix(&lower_part) {
                rest = after;
            } else {
                return false;
            }
        } else if idx == pat_parts.len() - 1 {
            return rest.ends_with(&lower_part);
        } else if let Some(pos) = rest.find(&lower_part) {
            rest = &rest[pos + lower_part.len()..];
        } else {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gh_releases_zsync_and_shorthand() {
        let src = parse_github_update_source(
            Some(
                "gh-releases-zsync|obsidianmd|obsidian-releases|latest|Obsidian-*x86_64.AppImage.zsync",
            ),
            None,
        );
        assert_eq!(
            src,
            Some(GitHubReleaseSource {
                owner: "obsidianmd".into(),
                repo: "obsidian-releases".into(),
                asset_pattern: Some("Obsidian-*x86_64.AppImage".into()),
            })
        );

        let custom =
            parse_github_update_source(None, Some("https://github.com/tunjayoff/appimagemanager"));
        assert_eq!(
            custom,
            Some(GitHubReleaseSource {
                owner: "tunjayoff".into(),
                repo: "appimagemanager".into(),
                asset_pattern: None,
            })
        );
    }

    #[test]
    fn version_comparison_reads_real_world_tags() {
        for (current, newer) in [
            ("1.0.4", "2.0.0"),
            ("v1.8", "v1.9.1"),
            ("1.0.0", "release-1.0.1"),
            ("2.1.2", "app-v2.1.3"),
            ("1.2.3.4", "1.2.3.5"),
            ("2024.01.05", "2024.01.15"),
            ("1.0.0-beta.1", "1.0.0"),
            ("1.0.0rc1", "1.0.0rc2"),
            ("7", "v8"),
        ] {
            assert!(is_newer_version(current, newer), "{current} < {newer}");
            assert!(!is_newer_version(newer, current), "{newer} > {current}");
        }
        for (current, same_or_unknown) in [
            ("2.0.0", "2.0.0"),
            ("1.0.0", "release-1.0.0"),
            ("1.8", "v1.8.0"),
            ("1.0.0-x86_64", "1.0.0"),
            ("unknown", "1.0.0"),
            ("1.0.0", "continuous"),
            ("nightly-a", "nightly-b"),
        ] {
            assert!(!is_newer_version(current, same_or_unknown), "{current}");
        }
        assert_eq!(
            ParsedVersion::find_in("app-v2.1.3-beta.1").map(|(text, _)| text),
            Some("2.1.3-beta.1")
        );
    }

    #[test]
    fn repository_input_is_validated() {
        for ok in [
            "owner/repo",
            " owner/my.repo_1 ",
            "https://github.com/owner/repo.git",
            "http://www.github.com/owner/repo/",
            "github.com/owner/repo/releases/latest",
        ] {
            assert!(validate_update_repo(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "owner",
            "owner/",
            "a/b/c",
            "https://gitlab.com/owner/repo",
            "owner/..",
            "own er/repo",
            "owner/repo?x=1",
        ] {
            assert!(validate_update_repo(bad).is_err(), "{bad}");
        }
        assert!(
            parse_github_update_source(Some("gh-releases-zsync|../..|x|latest|*"), None).is_none()
        );
    }

    fn asset(name: &str, digest: Option<&str>) -> GitHubAsset {
        GitHubAsset {
            name: name.into(),
            browser_download_url: format!("https://example.invalid/{name}"),
            size: None,
            digest: digest.map(|d| format!("sha256:{d}")),
        }
    }

    #[test]
    fn foreign_architectures_are_never_offered() {
        let pick = |names: &[&str], pattern: Option<&str>, arch: &str| {
            let assets: Vec<GitHubAsset> = names.iter().map(|n| asset(n, None)).collect();
            pick_best_appimage_asset(&assets, pattern, arch).map(|a| a.name.clone())
        };
        let x86 = "App-1-x86_64.AppImage";
        let arm = "App-1-arm64.AppImage";
        let plain = "Charm-1.AppImage";

        for foreign in [
            arm,
            "App-aarch64.AppImage",
            "App-armv7l.AppImage",
            "App-i386.AppImage",
        ] {
            assert_eq!(pick(&[foreign], None, "x86_64"), None, "{foreign}");
            assert_eq!(pick(&[foreign], Some("App-*.AppImage"), "x86_64"), None);
        }
        for foreign in [
            x86,
            "App-amd64.AppImage",
            "App_x64.AppImage",
            "App-x86-64.AppImage",
        ] {
            assert_eq!(pick(&[foreign], None, "aarch64"), None, "{foreign}");
        }
        assert_eq!(pick(&[arm, x86], None, "x86_64").as_deref(), Some(x86));
        assert_eq!(pick(&[arm, x86], None, "aarch64").as_deref(), Some(arm));
        assert_eq!(pick(&[arm, plain], None, "x86_64").as_deref(), Some(plain));
        assert_eq!(pick(&["A.AppImage", "B.AppImage"], None, "x86_64"), None);
        assert_eq!(
            pick(&["A.AppImage", "B.AppImage"], Some("b*.AppImage"), "x86_64").as_deref(),
            Some("B.AppImage")
        );
    }

    fn app(version: &str, sha: Option<&str>) -> AppRecord {
        AppRecord {
            id: uuid::Uuid::nil(),
            slug: "demo".into(),
            name: "Demo".into(),
            version: version.into(),
            comment: String::new(),
            categories: Vec::new(),
            install_mode: crate::model::InstallMode::Library,
            install_path: PathBuf::new(),
            executable_path: PathBuf::new(),
            bin_symlink: None,
            desktop_file: None,
            icon_name: None,
            installed_icons: Vec::new(),
            source_sha256: sha.map(ToOwned::to_owned),
            file_size: 0,
            update_info: None,
            custom_update_repo: None,
            exec_args: Vec::new(),
            exec_env: std::collections::BTreeMap::new(),
            recommended_qt_xcb: false,
            launch_profile: crate::model::LaunchProfile::default(),
            installed_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[test]
    fn release_evaluation_separates_every_outcome() {
        let evaluate = |version: &str, tag: &str, digest: Option<&str>| {
            let release = GitHubRelease {
                tag_name: tag.into(),
                html_url: None,
                body: None,
                assets: vec![asset("Demo.AppImage", digest)],
            };
            evaluate_release(&app(version, Some("aa")), release, None)
        };
        let is_available = |r: &Result<UpdateStatus>, version: &str| matches!(r, Ok(UpdateStatus::Available(c)) if c.latest_version == version);

        assert!(is_available(
            &evaluate("1.0.0", "release-1.1.0", None),
            "1.1.0"
        ));
        assert!(matches!(
            evaluate("1.0.0", "release-1.0.0", Some("bb")),
            Ok(UpdateStatus::UpToDate)
        ));
        // Same file, although the tag looks newer.
        assert!(matches!(
            evaluate("1.0.0", "v2.0.0", Some("AA")),
            Ok(UpdateStatus::UpToDate)
        ));
        // Unknown version: only the checksum can tell.
        assert!(is_available(
            &evaluate("unknown", "v2.0.0", Some("bb")),
            "2.0.0"
        ));
        assert!(matches!(
            evaluate("unknown", "v2.0.0", Some("aa")),
            Ok(UpdateStatus::UpToDate)
        ));
        assert!(evaluate("unknown", "v2.0.0", None).is_err());
    }

    #[tokio::test]
    async fn missing_and_invalid_sources_are_distinct() {
        let mut app = app("1.0.0", None);
        assert!(matches!(
            check_app_update(&app).await,
            Ok(UpdateStatus::NoSource)
        ));
        app.custom_update_repo = Some("not a repo".into());
        assert!(check_app_update(&app).await.is_err());
    }

    /// Serves one HTTP response with the given body and announced length.
    fn serve_once(body: &'static [u8], announced_len: usize) -> String {
        use std::io::{Read, Write};
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("addr: {e}"));
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.read(&mut [0u8; 4096]);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {announced_len}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(body);
            }
        });
        format!("http://{addr}/Demo.AppImage")
    }

    #[tokio::test]
    async fn failed_downloads_leave_nothing_behind() {
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let files = || std::fs::read_dir(tmp.path()).map(Iterator::count).ok();
        let candidate = |url: String, sha: Option<&str>| UpdateCandidate {
            app_id: uuid::Uuid::nil(),
            app_name: "Demo".into(),
            current_version: "1".into(),
            latest_version: "2".into(),
            download_url: url,
            asset_name: "Demo.AppImage".into(),
            asset_size: None,
            release_url: None,
            release_notes: None,
            expected_sha256: sha.map(ToOwned::to_owned),
        };

        let truncated = candidate(serve_once(b"abc", 100), None);
        assert!(matches!(
            download_update_asset(&truncated, tmp.path(), |_| {}).await,
            Err(AimError::Network(_))
        ));
        assert_eq!(files(), Some(0));

        let corrupt = candidate(serve_once(b"abc", 3), Some("00"));
        assert!(matches!(
            download_update_asset(&corrupt, tmp.path(), |_| {}).await,
            Err(AimError::IntegrityMismatch { .. })
        ));
        assert_eq!(files(), Some(0));

        let good = candidate(
            serve_once(b"abc", 3),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        );
        let path = download_update_asset(&good, tmp.path(), |ev| {
            assert_eq!(ev.stage, ProgressStage::Download);
        })
        .await;
        assert_eq!(
            path.ok().and_then(|p| std::fs::read(p).ok()).as_deref(),
            Some(b"abc".as_slice())
        );
        assert_eq!(files(), Some(1));
    }
}
