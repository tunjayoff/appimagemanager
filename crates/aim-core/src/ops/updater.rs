use crate::error::{AimError, Result};
use crate::model::{
    APP_VERSION, AppRecord, ProgressEvent, ProgressStage, UpdateCandidate, UpdateStatus,
};
use crate::paths::AppPaths;
use semver::Prerelease;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tracing::{debug, warn};

const GITHUB_API_BASE: &str = "https://api.github.com";
const STALE_DOWNLOAD_AGE: Duration = Duration::from_secs(60 * 60);
/// Hard safety ceiling (4 GiB) when a release omits `asset_size` or announces an absurd size.
const MAX_DOWNLOAD_BYTES: u64 = 4 * 1024 * 1024 * 1024;

static SHARED_HTTP_CLIENT: OnceLock<std::result::Result<reqwest::Client, String>> = OnceLock::new();

/// Parsed update source specification (either from `.upd_info` or manual `owner/repo`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubReleaseSource {
    pub owner: String,
    pub repo: String,
    /// Optional release tag/channel from `.upd_info` (`None` means `/releases/latest`).
    pub tag: Option<String>,
    pub asset_pattern: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleaseChannel<'a> {
    Latest,
    LatestPre,
    LatestAll,
    Tag(&'a str),
}

impl GitHubReleaseSource {
    fn channel(&self) -> ReleaseChannel<'_> {
        match self.tag.as_deref() {
            None => ReleaseChannel::Latest,
            Some(t) if t.eq_ignore_ascii_case("latest-pre") => ReleaseChannel::LatestPre,
            Some(t) if t.eq_ignore_ascii_case("latest-all") => ReleaseChannel::LatestAll,
            Some(t) => ReleaseChannel::Tag(t),
        }
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: Option<String>,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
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
            let raw_tag = parts[2].trim();
            let raw_pattern = parts[3].trim();
            let pattern = raw_pattern
                .strip_suffix(".zsync")
                .unwrap_or(raw_pattern)
                .to_owned();
            let tag = if raw_tag.eq_ignore_ascii_case("latest") {
                None
            } else if is_valid_tag(raw_tag) {
                Some(raw_tag.to_owned())
            } else {
                return None;
            };
            if is_valid_owner(owner) && is_valid_repo(repo) {
                return Some(GitHubReleaseSource {
                    owner: owner.to_owned(),
                    repo: repo.to_owned(),
                    tag,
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
        tag: None,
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

fn is_valid_tag(tag: &str) -> bool {
    (1..=128).contains(&tag.len())
        && !tag.starts_with('.')
        && !tag.ends_with('.')
        && !tag.contains("..")
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+'))
}

fn release_api_url(api_base: &str, source: &GitHubReleaseSource) -> String {
    let base = api_base.trim_end_matches('/');
    match source.channel() {
        ReleaseChannel::Latest => format!(
            "{base}/repos/{}/{}/releases/latest",
            source.owner, source.repo
        ),
        ReleaseChannel::LatestPre | ReleaseChannel::LatestAll => format!(
            "{base}/repos/{}/{}/releases?per_page=30",
            source.owner, source.repo
        ),
        ReleaseChannel::Tag(tag) => format!(
            "{base}/repos/{}/{}/releases/tags/{tag}",
            source.owner, source.repo
        ),
    }
}

async fn send_github_request(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
) -> Result<reqwest::Response> {
    let mut request = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request
        .send()
        .await
        .map_err(|e| AimError::Network(e.to_string()))
}

fn github_token() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"].into_iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

fn is_rate_limited_403(headers: &reqwest::header::HeaderMap) -> bool {
    let remaining_zero = headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim() == "0");
    remaining_zero || headers.contains_key(reqwest::header::RETRY_AFTER)
}

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    if let Some(secs) = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        return Some(secs);
    }
    let reset_epoch = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())?;
    let now_epoch = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(reset_epoch.saturating_sub(now_epoch))
}

/// Checks GitHub Releases for a newer version of `app`.
///
/// Fails when the custom repository is invalid, the request fails, or the installed version
/// cannot be compared with the release.
pub async fn check_app_update(app: &AppRecord) -> Result<UpdateStatus> {
    check_app_update_with(
        app,
        shared_http_client()?,
        GITHUB_API_BASE,
        github_token().as_deref(),
    )
    .await
}

async fn check_app_update_with(
    app: &AppRecord,
    client: &reqwest::Client,
    api_base: &str,
    token: Option<&str>,
) -> Result<UpdateStatus> {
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

    let url = release_api_url(api_base, &source);
    let repo_slug = format!("{}/{}", source.owner, source.repo);
    debug!("Checking GitHub release for '{}': {url}", app.name);

    let token = token.map(str::trim).filter(|t| !t.is_empty());
    let mut resp = send_github_request(client, &url, token).await?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED && token.is_some() {
        warn!(
            "GitHub API rejected token with 401 Unauthorized for {repo_slug}; \
             retrying without authentication"
        );
        resp = send_github_request(client, &url, None).await?;
    }

    let status = resp.status();
    if !status.is_success() {
        if status == reqwest::StatusCode::NOT_FOUND {
            return Err(AimError::ReleaseNotFound {
                repo: repo_slug,
                tag: source.tag,
            });
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || (status == reqwest::StatusCode::FORBIDDEN && is_rate_limited_403(resp.headers()))
        {
            return Err(AimError::RateLimited {
                repo: repo_slug,
                retry_after_secs: parse_retry_after(resp.headers()),
            });
        }
        return Err(AimError::Network(format!(
            "GitHub API returned {status} for {repo_slug}"
        )));
    }

    let release: GitHubRelease = match source.channel() {
        ReleaseChannel::Latest | ReleaseChannel::Tag(_) => resp
            .json()
            .await
            .map_err(|e| AimError::Network(format!("invalid GitHub release JSON: {e}")))?,
        ReleaseChannel::LatestPre => {
            let releases: Vec<GitHubRelease> = resp
                .json()
                .await
                .map_err(|e| AimError::Network(format!("invalid GitHub release JSON: {e}")))?;
            releases
                .into_iter()
                .find(|r| !r.draft && r.prerelease)
                .ok_or_else(|| AimError::ReleaseNotFound {
                    repo: repo_slug,
                    tag: source.tag.clone(),
                })?
        }
        ReleaseChannel::LatestAll => {
            let releases: Vec<GitHubRelease> = resp
                .json()
                .await
                .map_err(|e| AimError::Network(format!("invalid GitHub release JSON: {e}")))?;
            releases
                .into_iter()
                .find(|r| !r.draft)
                .ok_or_else(|| AimError::ReleaseNotFound {
                    repo: repo_slug,
                    tag: source.tag.clone(),
                })?
        }
    };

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
    let expected_sha256 = parse_asset_sha256(
        asset.digest.as_deref(),
        &app.name,
        &release.tag_name,
        &asset.name,
    );

    // The checksum settles what version strings cannot: apps that forget to bump their embedded
    // version, or that have none at all.
    match (&expected_sha256, &app.source_sha256) {
        (Some(remote), Some(local)) if remote.eq_ignore_ascii_case(local) => {
            return Ok(UpdateStatus::UpToDate);
        }
        (Some(_), Some(_)) => {}
        _ if ordering.is_none() => {
            return Err(AimError::VersionComparisonFailed {
                current: app.version.clone(),
                release: release.tag_name,
            });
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

/// Extracts a verified-format SHA-256 hex digest from a GitHub asset's `digest` field,
/// logging a warning when the digest is absent, malformed, or uses an unsupported algorithm.
fn parse_asset_sha256(
    raw_digest: Option<&str>,
    app_name: &str,
    tag_name: &str,
    asset_name: &str,
) -> Option<String> {
    let Some(raw) = raw_digest.map(str::trim).filter(|s| !s.is_empty()) else {
        warn!(
            "Release '{tag_name}' for '{app_name}' provides no SHA-256 digest for '{asset_name}'; \
             download integrity will not be verified"
        );
        return None;
    };
    let Some(hex_digest) = raw.strip_prefix("sha256:") else {
        warn!(
            "Release '{tag_name}' for '{app_name}' uses an unrecognized digest format for \
             '{asset_name}': '{raw}'; skipping digest verification"
        );
        return None;
    };
    if hex_digest.is_empty() || !hex_digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        warn!(
            "Release '{tag_name}' for '{app_name}' has a malformed SHA-256 digest for \
             '{asset_name}': '{raw}'; skipping digest verification"
        );
        return None;
    }
    Some(hex_digest.to_owned())
}

/// Deletes abandoned partial (`.tmp*`) and leftover `.AppImage` downloads whose process ended
/// before it could finish or clean up.
///
/// A running download writes to its file all the time and gives up after a minute without data,
/// so an hour without changes means that nobody is using the file any more.
pub fn remove_stale_downloads(paths: &AppPaths) {
    for entry in std::fs::read_dir(paths.downloads_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let is_download_artifact =
            name.starts_with(".tmp") || name.to_ascii_lowercase().ends_with(".appimage");
        let is_stale = is_download_artifact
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
/// The file appears under a unique final name only when it is complete and verified. A failed or
/// cancelled download leaves nothing behind.
pub async fn download_update_asset<F>(
    candidate: &UpdateCandidate,
    dest_dir: &Path,
    on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(ProgressEvent),
{
    download_update_asset_with(
        candidate,
        dest_dir,
        shared_http_client()?,
        MAX_DOWNLOAD_BYTES,
        on_progress,
    )
    .await
}

/// Produces a unique filename in the downloads directory without changing the name derived
/// from the filename (e.g. Type 1 AppImages): the unique suffix starts with a digit (`0<uuid>`)
/// so `derive_name_from_filename` stops before it.
fn unique_download_name(asset_name: &str) -> String {
    let safe_name = Path::new(asset_name)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && !matches!(*s, "." | ".."))
        .unwrap_or("update.AppImage");
    let unique = format!("0{}", uuid::Uuid::new_v4().simple());
    match safe_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            format!("{stem}-{unique}.{ext}")
        }
        _ => format!("{safe_name}-{unique}"),
    }
}

async fn download_update_asset_with<F>(
    candidate: &UpdateCandidate,
    dest_dir: &Path,
    client: &reqwest::Client,
    max_bytes: u64,
    mut on_progress: F,
) -> Result<PathBuf>
where
    F: FnMut(ProgressEvent),
{
    tokio::fs::create_dir_all(dest_dir).await?;
    let dest_path = dest_dir.join(unique_download_name(&candidate.asset_name));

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

    let size_limit = candidate
        .asset_size
        .map_or(max_bytes, |announced| announced.min(max_bytes));
    if let Some(content_length) = resp.content_length()
        && content_length > size_limit
    {
        return Err(AimError::Network(format!(
            "download size ({content_length} bytes) exceeds allowed limit ({size_limit} bytes)"
        )));
    }

    let total = resp.content_length().or(candidate.asset_size).unwrap_or(0);
    let partial = tempfile::NamedTempFile::new_in(dest_dir)?;
    let mut file = tokio::fs::File::from_std(partial.reopen()?);
    let mut hasher = candidate.expected_sha256.as_ref().map(|_| Sha256::new());
    let mut downloaded = 0u64;

    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| AimError::Network(e.to_string()))?
    {
        let next_downloaded = downloaded.saturating_add(chunk.len() as u64);
        if next_downloaded > size_limit {
            return Err(AimError::Network(format!(
                "download exceeded allowed size limit ({size_limit} bytes)"
            )));
        }
        if let Some(h) = &mut hasher {
            h.update(&chunk);
        }
        file.write_all(&chunk).await?;
        downloaded = next_downloaded;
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

    if let Some(expected_size) = candidate.asset_size
        && downloaded != expected_size
    {
        return Err(AimError::Network(format!(
            "download incomplete: received {downloaded} bytes, expected {expected_size} bytes"
        )));
    }

    if let (Some(expected), Some(h)) = (&candidate.expected_sha256, hasher) {
        let actual = hex::encode(h.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(AimError::IntegrityMismatch {
                expected: expected.clone(),
                actual,
            });
        }
    } else {
        warn!(
            "Downloaded '{}' without SHA-256 verification (no recognized digest available)",
            candidate.asset_name
        );
    }

    partial
        .persist_noclobber(&dest_path)
        .map_err(|e| AimError::Io(e.error))?;
    Ok(dest_path)
}

fn shared_http_client() -> Result<&'static reqwest::Client> {
    SHARED_HTTP_CLIENT
        .get_or_init(|| build_http_client(true).map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| AimError::Network(e.clone()))
}

fn build_http_client(https_only: bool) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .https_only(https_only)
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
        .replace("x86-64", "x8664")
        .replace("x86.64", "x8664");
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
    /// Pre-release label (normalised to lowercase with leading zeros removed from numeric parts).
    pre_release: Prerelease,
    /// Pure numeric post-release revision suffix like `-1` in `1.2.3-1`, without trailing zeros.
    revision: Vec<u64>,
}

enum VersionSuffix {
    None,
    PreRelease { len: usize, value: Prerelease },
    Revision { len: usize, numbers: Vec<u64> },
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
        let (suffix_len, pre_release, revision) = match Self::parse_suffix(&text[digits.len()..]) {
            VersionSuffix::None => (0, Prerelease::EMPTY, Vec::new()),
            VersionSuffix::PreRelease { len, value } => (len, value, Vec::new()),
            VersionSuffix::Revision { len, numbers } => (len, Prerelease::EMPTY, numbers),
        };
        let version = Self {
            numbers,
            pre_release,
            revision,
        };
        Some((&text[..digits.len() + suffix_len], version))
    }

    /// Parses either a pre-release marker (`-alpha.1`, `-RC.01`, `rc2`) or a pure numeric
    /// post-release revision (`-1`, `-2.1`). Other suffixes (`-x86_64`, `-linux`) are ignored.
    fn parse_suffix(rest: &str) -> VersionSuffix {
        const MARKERS: &[&str] = &[
            "alpha", "beta", "canary", "dev", "insider", "nightly", "pre", "rc", "snapshot",
        ];
        let after_sep = rest.trim_start_matches(['-', '.', '_', '~']);
        let sep_len = rest.len() - after_sep.len();
        let token_len = after_sep
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '.')
            .unwrap_or(after_sep.len());
        let token = after_sep[..token_len].trim_end_matches('.');
        if token.is_empty() {
            return VersionSuffix::None;
        }

        // Pure numeric `-N` / `-N.M` suffixes are packaging/post-release revisions (`1.2.3-1 > 1.2.3`).
        if rest.starts_with('-')
            && let Ok(mut rev) = token
                .split('.')
                .map(str::parse::<u64>)
                .collect::<std::result::Result<Vec<_>, _>>()
        {
            while rev.last() == Some(&0) {
                rev.pop();
            }
            return VersionSuffix::Revision {
                len: sep_len + token.len(),
                numbers: rev,
            };
        }

        let lower = token.to_ascii_lowercase();
        if !MARKERS.iter().any(|m| lower.starts_with(m)) {
            return VersionSuffix::None;
        }

        let normalized = normalize_prerelease(&lower);
        match Prerelease::new(&normalized) {
            Ok(value) if !value.is_empty() => VersionSuffix::PreRelease {
                len: sep_len + token.len(),
                value,
            },
            _ => VersionSuffix::None,
        }
    }
}

/// Normalises a lowercase pre-release string for SemVer comparison by stripping leading zeros
/// from purely numeric dot-separated identifiers (e.g. `rc.01` -> `rc.1`).
fn normalize_prerelease(lower: &str) -> String {
    lower
        .split('.')
        .filter(|part| !part.is_empty())
        .map(|part| {
            if part.bytes().all(|b| b.is_ascii_digit()) {
                let stripped = part.trim_start_matches('0');
                if stripped.is_empty() { "0" } else { stripped }
            } else {
                part
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| self.pre_release.cmp(&other.pre_release))
            .then_with(|| self.revision.cmp(&other.revision))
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
                tag: None,
                asset_pattern: Some("Obsidian-*x86_64.AppImage".into()),
            })
        );

        let continuous = parse_github_update_source(
            Some("gh-releases-zsync|owner|repo|continuous|App-*x86_64.AppImage.zsync"),
            None,
        );
        assert_eq!(
            continuous,
            Some(GitHubReleaseSource {
                owner: "owner".into(),
                repo: "repo".into(),
                tag: Some("continuous".into()),
                asset_pattern: Some("App-*x86_64.AppImage".into()),
            })
        );

        let tagged = parse_github_update_source(
            Some("gh-releases-zsync|owner|repo|v1.2.3-rc.1+build.4|*AppImage.zsync"),
            None,
        );
        assert_eq!(
            tagged.as_ref().and_then(|s| s.tag.as_deref()),
            Some("v1.2.3-rc.1+build.4")
        );

        // Invalid or path-traversal tags must be rejected (fail-closed).
        for bad_tag in ["", "../evil", "a/b", "tag?x=1", ".hidden", "trail.", "a b"] {
            let info = format!("gh-releases-zsync|owner|repo|{bad_tag}|*.AppImage.zsync");
            assert!(
                parse_github_update_source(Some(&info), None).is_none(),
                "tag '{bad_tag}' should be rejected"
            );
        }

        let custom =
            parse_github_update_source(None, Some("https://github.com/tunjayoff/appimagemanager"));
        assert_eq!(
            custom,
            Some(GitHubReleaseSource {
                owner: "tunjayoff".into(),
                repo: "appimagemanager".into(),
                tag: None,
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
            ("1.0.0-rc.01", "1.0.0"),
            ("1.0.0-rc.01", "1.0.0-rc.2"),
            ("1.0.0-rc.02", "1.0.0-rc.10"),
            ("1.0.0-alpha.1", "1.0.0-BETA.1"),
            ("1.0.0-BETA.1", "1.0.0-RC.01"),
            ("1.0.0rc1", "1.0.0rc2"),
            ("1.2.3", "1.2.3-1"),
            ("1.2.3-1", "1.2.3-2"),
            ("1.2.3-2", "1.2.3-10"),
            ("1.2.3-1", "1.2.4"),
            ("1.2.3-rc.1", "1.2.3-1"),
            ("1.2.3", "1.2.3-1-x86_64"),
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
            ("1.0.0-rc.01", "1.0.0-RC.1"),
            ("1.2.3-0", "1.2.3"),
            ("unknown", "1.0.0"),
            ("1.0.0", "continuous"),
            ("nightly-a", "nightly-b"),
        ] {
            assert!(
                !is_newer_version(current, same_or_unknown),
                "{current} vs {same_or_unknown}"
            );
        }
        assert_eq!(
            ParsedVersion::find_in("app-v2.1.3-beta.1").map(|(text, _)| text),
            Some("2.1.3-beta.1")
        );
        assert_eq!(
            ParsedVersion::find_in("App-1.2.3-1-x86_64.AppImage").map(|(text, _)| text),
            Some("1.2.3-1")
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
        let x86_dot = "App-1-x86.64.AppImage";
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
            x86_dot,
            "App-amd64.AppImage",
            "App_x64.AppImage",
            "App-x86-64.AppImage",
        ] {
            assert_eq!(pick(&[foreign], None, "aarch64"), None, "{foreign}");
        }
        assert_eq!(pick(&[arm, x86], None, "x86_64").as_deref(), Some(x86));
        assert_eq!(
            pick(&[arm, x86_dot], None, "x86_64").as_deref(),
            Some(x86_dot)
        );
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
                draft: false,
                prerelease: false,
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
        assert!(matches!(
            evaluate("unknown", "v2.0.0", None),
            Err(AimError::VersionComparisonFailed { .. })
        ));
        // Unrecognized or malformed digest is ignored rather than treated as valid sha256.
        assert_eq!(
            parse_asset_sha256(Some("sha512:abcdef"), "Demo", "v2.0.0", "Demo.AppImage"),
            None
        );
        assert_eq!(
            parse_asset_sha256(Some("sha256:not-hex!"), "Demo", "v2.0.0", "Demo.AppImage"),
            None
        );
        assert_eq!(
            parse_asset_sha256(Some("sha256:"), "Demo", "v2.0.0", "Demo.AppImage"),
            None
        );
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

    fn test_http_client() -> reqwest::Client {
        build_http_client(false).unwrap_or_else(|e| panic!("client: {e}"))
    }

    /// Serves a sequence of raw HTTP responses and returns `(base_url, captured_requests_receiver)`.
    fn serve_raw_sequence(
        responses: Vec<(&'static str, &'static str, Vec<u8>)>,
    ) -> (String, std::sync::mpsc::Receiver<String>) {
        use std::io::{Read, Write};
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("addr: {e}"));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for (status_line, extra_headers, body) in responses {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let _ = tx.send(req);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status_line}\r\n{extra_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(&body);
                }
            }
        });
        (format!("http://{addr}"), rx)
    }

    /// Serves one raw HTTP response and returns `(base_url, captured_request_receiver)`.
    fn serve_raw_once(
        status_line: &'static str,
        extra_headers: &'static str,
        body: Vec<u8>,
    ) -> (String, std::sync::mpsc::Receiver<String>) {
        serve_raw_sequence(vec![(status_line, extra_headers, body)])
    }

    /// Serves one HTTP 200 response with the given body and announced length.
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

    /// Serves one HTTP 200 response with no `Content-Length` header (connection-delimited stream).
    fn serve_without_length(body: &'static [u8]) -> String {
        use std::io::{Read, Write};
        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("bind: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("addr: {e}"));
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.read(&mut [0u8; 4096]);
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(body);
            }
        });
        format!("http://{addr}/Demo.AppImage")
    }

    #[tokio::test]
    async fn check_app_update_handles_tags_auth_and_http_errors() {
        let client = test_http_client();
        let release_json = serde_json::json!({
            "tag_name": "v2.0.0",
            "html_url": "https://github.com/owner/repo/releases/tag/v2.0.0",
            "body": "Release notes",
            "assets": [{
                "name": "Demo.AppImage",
                "browser_download_url": "https://github.com/owner/repo/releases/download/v2.0.0/Demo.AppImage",
                "size": 1024,
                "digest": "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            }]
        })
        .to_string();

        // 200 OK on default /releases/latest channel (no Authorization header when token is None).
        let (base, latest_rx) = serve_raw_once(
            "200 OK",
            "Content-Type: application/json\r\n",
            release_json.as_bytes().to_vec(),
        );
        let mut latest_app = app("1.0.0", None);
        latest_app.custom_update_repo = Some("owner/repo".into());
        let latest_status = check_app_update_with(&latest_app, &client, &base, None)
            .await
            .unwrap_or_else(|e| panic!("expected ok: {e}"));
        assert!(matches!(latest_status, UpdateStatus::Available(_)));
        let latest_req = latest_rx.recv().unwrap_or_else(|e| panic!("req: {e}"));
        assert!(
            latest_req.starts_with("GET /repos/owner/repo/releases/latest HTTP/1.1"),
            "unexpected request line: {latest_req}"
        );
        assert!(
            !latest_req.to_ascii_lowercase().contains("authorization:"),
            "unexpected authorization header: {latest_req}"
        );

        // 200 OK on custom tag channel + Bearer token header.
        let (base, req_rx) = serve_raw_once(
            "200 OK",
            "Content-Type: application/json\r\n",
            release_json.into_bytes(),
        );
        let mut tagged_app = app("1.0.0", None);
        tagged_app.update_info =
            Some("gh-releases-zsync|owner|repo|continuous|Demo*.AppImage.zsync".into());
        let status = check_app_update_with(&tagged_app, &client, &base, Some("secret-token"))
            .await
            .unwrap_or_else(|e| panic!("expected ok: {e}"));
        assert!(matches!(
            status,
            UpdateStatus::Available(ref c) if c.latest_version == "2.0.0" && c.asset_size == Some(1024)
        ));
        let raw_req = req_rx.recv().unwrap_or_else(|e| panic!("req: {e}"));
        assert!(
            raw_req.starts_with("GET /repos/owner/repo/releases/tags/continuous HTTP/1.1"),
            "unexpected request line: {raw_req}"
        );
        assert!(
            raw_req
                .to_ascii_lowercase()
                .contains("authorization: bearer secret-token"),
            "missing bearer token in request: {raw_req}"
        );

        // 404 Not Found -> ReleaseNotFound.
        let (base, _) = serve_raw_once("404 Not Found", "", b"{}".to_vec());
        let err = check_app_update_with(&tagged_app, &client, &base, None).await;
        assert!(matches!(
            err,
            Err(AimError::ReleaseNotFound { ref repo, ref tag })
                if repo == "owner/repo" && tag.as_deref() == Some("continuous")
        ));

        // 403 Forbidden with X-RateLimit-Remaining: 0 -> RateLimited.
        let (base, _) = serve_raw_once(
            "403 Forbidden",
            "X-RateLimit-Remaining: 0\r\nX-RateLimit-Reset: 4102444800\r\n",
            b"{}".to_vec(),
        );
        let err = check_app_update_with(&tagged_app, &client, &base, None).await;
        assert!(matches!(
            err,
            Err(AimError::RateLimited {
                ref repo,
                retry_after_secs: Some(_),
            }) if repo == "owner/repo"
        ));

        // 403 Forbidden without rate-limit headers -> generic Network error.
        let (base, _) = serve_raw_once("403 Forbidden", "", b"{}".to_vec());
        let err = check_app_update_with(&tagged_app, &client, &base, None).await;
        assert!(matches!(err, Err(AimError::Network(_))));

        // 429 Too Many Requests with Retry-After -> RateLimited with exact seconds.
        let (base, _) = serve_raw_once(
            "429 Too Many Requests",
            "Retry-After: 45\r\n",
            b"{}".to_vec(),
        );
        let err = check_app_update_with(&tagged_app, &client, &base, None).await;
        assert!(matches!(
            err,
            Err(AimError::RateLimited {
                ref repo,
                retry_after_secs: Some(45),
            }) if repo == "owner/repo"
        ));

        // 200 OK with corrupt JSON -> Network error.
        let (base, _) = serve_raw_once(
            "200 OK",
            "Content-Type: application/json\r\n",
            b"{not valid json".to_vec(),
        );
        let err = check_app_update_with(&tagged_app, &client, &base, None).await;
        assert!(matches!(err, Err(AimError::Network(_))));
    }

    #[tokio::test]
    async fn failed_downloads_leave_nothing_behind() {
        let client = test_http_client();
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));
        let files = || std::fs::read_dir(tmp.path()).map(Iterator::count).ok();
        let candidate = |url: String, size: Option<u64>, sha: Option<&str>| UpdateCandidate {
            app_id: uuid::Uuid::nil(),
            app_name: "Demo".into(),
            current_version: "1".into(),
            latest_version: "2".into(),
            download_url: url,
            asset_name: "Demo.AppImage".into(),
            asset_size: size,
            release_url: None,
            release_notes: None,
            expected_sha256: sha.map(ToOwned::to_owned),
        };

        // Production download client enforces https_only(true) and refuses plain HTTP.
        let plain_http = candidate(serve_once(b"abc", 3), Some(3), None);
        assert!(matches!(
            download_update_asset(&plain_http, tmp.path(), |_| {}).await,
            Err(AimError::Network(_))
        ));
        assert_eq!(files(), Some(0));

        // Truncated transfer fails and cleans up temp file.
        let truncated = candidate(serve_once(b"abc", 100), Some(100), None);
        assert!(matches!(
            download_update_asset_with(&truncated, tmp.path(), &client, MAX_DOWNLOAD_BYTES, |_| {})
                .await,
            Err(AimError::Network(_))
        ));
        assert_eq!(files(), Some(0));

        // Streaming SHA-256 mismatch fails and cleans up temp file.
        let corrupt = candidate(serve_once(b"abc", 3), Some(3), Some("00"));
        assert!(matches!(
            download_update_asset_with(&corrupt, tmp.path(), &client, MAX_DOWNLOAD_BYTES, |_| {})
                .await,
            Err(AimError::IntegrityMismatch { .. })
        ));
        assert_eq!(files(), Some(0));

        // Announced Content-Length larger than candidate.asset_size is rejected before writing.
        let too_big_header = candidate(serve_once(b"abcdef", 6), Some(4), None);
        assert!(matches!(
            download_update_asset_with(
                &too_big_header,
                tmp.path(),
                &client,
                MAX_DOWNLOAD_BYTES,
                |_| {}
            )
            .await,
            Err(AimError::Network(_))
        ));
        assert_eq!(files(), Some(0));

        // Streamed body exceeding candidate.asset_size without Content-Length is aborted.
        let too_big_stream = candidate(serve_without_length(b"abcdef"), Some(4), None);
        assert!(matches!(
            download_update_asset_with(
                &too_big_stream,
                tmp.path(),
                &client,
                MAX_DOWNLOAD_BYTES,
                |_| {}
            )
            .await,
            Err(AimError::Network(_))
        ));
        assert_eq!(files(), Some(0));

        // Streamed body exceeding global safety cap is aborted even when asset_size is None.
        let over_cap = candidate(serve_without_length(b"abcdef"), None, None);
        assert!(matches!(
            download_update_asset_with(&over_cap, tmp.path(), &client, 5, |_| {}).await,
            Err(AimError::Network(_))
        ));
        assert_eq!(files(), Some(0));

        // Streamed body shorter than candidate.asset_size without Content-Length is rejected.
        let short_stream = candidate(serve_without_length(b"abc"), Some(1000), None);
        assert!(matches!(
            download_update_asset_with(
                &short_stream,
                tmp.path(),
                &client,
                MAX_DOWNLOAD_BYTES,
                |_| {}
            )
            .await,
            Err(AimError::Network(_))
        ));
        assert_eq!(files(), Some(0));

        // Two valid downloads of the same asset get unique filenames and do not overwrite each other.
        let sha_abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let good1 = candidate(serve_once(b"abc", 3), Some(3), Some(sha_abc));
        let path1 =
            download_update_asset_with(&good1, tmp.path(), &client, MAX_DOWNLOAD_BYTES, |ev| {
                assert_eq!(ev.stage, ProgressStage::Download);
            })
            .await
            .unwrap_or_else(|e| panic!("download 1: {e}"));
        let good2 = candidate(serve_once(b"abc", 3), Some(3), Some(sha_abc));
        let path2 =
            download_update_asset_with(&good2, tmp.path(), &client, MAX_DOWNLOAD_BYTES, |_| {})
                .await
                .unwrap_or_else(|e| panic!("download 2: {e}"));
        assert_ne!(path1, path2);
        assert_eq!(
            std::fs::read(&path1).ok().as_deref(),
            Some(b"abc".as_slice())
        );
        assert_eq!(
            std::fs::read(&path2).ok().as_deref(),
            Some(b"abc".as_slice())
        );
        assert_eq!(files(), Some(2));
    }

    #[tokio::test]
    async fn check_app_update_supports_latest_pre_latest_all_and_401_fallback() {
        let client = test_http_client();
        let make_release = |tag: &str, draft: bool, prerelease: bool| {
            serde_json::json!({
                "tag_name": tag,
                "draft": draft,
                "prerelease": prerelease,
                "assets": [{
                    "name": "Demo.AppImage",
                    "browser_download_url": format!("https://github.com/owner/repo/releases/download/{tag}/Demo.AppImage"),
                    "size": 512,
                    "digest": null
                }]
            })
        };

        // latest-pre skips drafts and stable releases, picking the newest non-draft prerelease.
        let list_for_pre = serde_json::json!([
            make_release("v3.0.0-alpha.1", true, true),
            make_release("v2.1.0", false, false),
            make_release("v2.0.0-rc.1", false, true),
            make_release("v1.9.0-rc.1", false, true),
        ])
        .to_string();
        let (base, rx) = serve_raw_once(
            "200 OK",
            "Content-Type: application/json\r\n",
            list_for_pre.into_bytes(),
        );
        let mut pre_app = app("1.0.0", None);
        pre_app.update_info =
            Some("gh-releases-zsync|owner|repo|latest-pre|Demo*.AppImage.zsync".into());
        let status = check_app_update_with(&pre_app, &client, &base, None)
            .await
            .unwrap_or_else(|e| panic!("latest-pre: {e}"));
        assert!(matches!(
            status,
            UpdateStatus::Available(ref c) if c.latest_version == "2.0.0-rc.1"
        ));
        let req = rx.recv().unwrap_or_else(|e| panic!("req: {e}"));
        assert!(
            req.starts_with("GET /repos/owner/repo/releases?per_page=30 HTTP/1.1"),
            "unexpected request: {req}"
        );

        // latest-pre with only stable releases returns ReleaseNotFound.
        let only_stable = serde_json::json!([make_release("v2.1.0", false, false)]).to_string();
        let (base, _) = serve_raw_once(
            "200 OK",
            "Content-Type: application/json\r\n",
            only_stable.into_bytes(),
        );
        let err = check_app_update_with(&pre_app, &client, &base, None).await;
        assert!(matches!(
            err,
            Err(AimError::ReleaseNotFound { ref repo, ref tag })
                if repo == "owner/repo" && tag.as_deref() == Some("latest-pre")
        ));

        // latest-all skips drafts and picks the newest release (stable or prerelease).
        let list_for_all = serde_json::json!([
            make_release("v3.0.0", true, false),
            make_release("v2.2.0-beta.1", false, true),
            make_release("v2.1.0", false, false),
        ])
        .to_string();
        let (base, rx) = serve_raw_once(
            "200 OK",
            "Content-Type: application/json\r\n",
            list_for_all.into_bytes(),
        );
        let mut all_app = app("1.0.0", None);
        all_app.update_info =
            Some("gh-releases-zsync|owner|repo|latest-all|Demo*.AppImage.zsync".into());
        let status = check_app_update_with(&all_app, &client, &base, None)
            .await
            .unwrap_or_else(|e| panic!("latest-all: {e}"));
        assert!(matches!(
            status,
            UpdateStatus::Available(ref c) if c.latest_version == "2.2.0-beta.1"
        ));
        let req = rx.recv().unwrap_or_else(|e| panic!("req: {e}"));
        assert!(
            req.starts_with("GET /repos/owner/repo/releases?per_page=30 HTTP/1.1"),
            "unexpected request: {req}"
        );

        // latest-all with only drafts returns ReleaseNotFound.
        let only_drafts = serde_json::json!([make_release("v3.0.0", true, false)]).to_string();
        let (base, _) = serve_raw_once(
            "200 OK",
            "Content-Type: application/json\r\n",
            only_drafts.into_bytes(),
        );
        let err = check_app_update_with(&all_app, &client, &base, None).await;
        assert!(matches!(
            err,
            Err(AimError::ReleaseNotFound { ref repo, ref tag })
                if repo == "owner/repo" && tag.as_deref() == Some("latest-all")
        ));

        // Expired/invalid token returning 401 is retried once without Authorization header.
        let single_release = make_release("v2.5.0", false, false).to_string();
        let (base, rx) = serve_raw_sequence(vec![
            ("401 Unauthorized", "", b"{}".to_vec()),
            (
                "200 OK",
                "Content-Type: application/json\r\n",
                single_release.into_bytes(),
            ),
        ]);
        let mut pub_app = app("1.0.0", None);
        pub_app.custom_update_repo = Some("owner/repo".into());
        let status = check_app_update_with(&pub_app, &client, &base, Some("expired-token"))
            .await
            .unwrap_or_else(|e| panic!("401 fallback: {e}"));
        assert!(matches!(
            status,
            UpdateStatus::Available(ref c) if c.latest_version == "2.5.0"
        ));
        let first_req = rx.recv().unwrap_or_else(|e| panic!("req 1: {e}"));
        let second_req = rx.recv().unwrap_or_else(|e| panic!("req 2: {e}"));
        assert!(
            first_req
                .to_ascii_lowercase()
                .contains("authorization: bearer expired-token"),
            "first request should include token: {first_req}"
        );
        assert!(
            !second_req.to_ascii_lowercase().contains("authorization:"),
            "retry request must omit token: {second_req}"
        );
    }

    #[tokio::test]
    async fn downloaded_filename_preserves_derived_app_name() {
        // Minimal valid 64-byte Type 1 AppImage (ELF64 LE + "AI\x01" magic): its name comes
        // solely from the filename via `derive_name_from_filename`.
        static TYPE1_BYTES: [u8; 64] = {
            let mut buf = [0u8; 64];
            buf[0] = 0x7f;
            buf[1] = b'E';
            buf[2] = b'L';
            buf[3] = b'F';
            buf[4] = 2; // ELF64
            buf[5] = 1; // little-endian
            buf[8] = b'A';
            buf[9] = b'I';
            buf[10] = 1; // Type 1
            buf
        };

        let client = test_http_client();
        let tmp = tempfile::TempDir::new().unwrap_or_else(|e| panic!("tempdir: {e}"));

        for (asset_name, expected_name, expected_slug) in [
            ("Legacy.AppImage", "Legacy", "legacy"),
            ("Legacy-1.1-x86_64.AppImage", "Legacy", "legacy"),
            ("My-Cool_App-2.0.AppImage", "My Cool App", "my-cool-app"),
            ("7zip.AppImage", "7zip", "7zip"),
        ] {
            let candidate = UpdateCandidate {
                app_id: uuid::Uuid::nil(),
                app_name: expected_name.into(),
                current_version: "1.0".into(),
                latest_version: "1.1".into(),
                download_url: serve_once(&TYPE1_BYTES, TYPE1_BYTES.len()),
                asset_name: asset_name.into(),
                asset_size: Some(TYPE1_BYTES.len() as u64),
                release_url: None,
                release_notes: None,
                expected_sha256: None,
            };
            let path = download_update_asset_with(
                &candidate,
                tmp.path(),
                &client,
                MAX_DOWNLOAD_BYTES,
                |_| {},
            )
            .await
            .unwrap_or_else(|e| panic!("download {asset_name}: {e}"));
            assert!(
                path.file_name()
                    .and_then(|s| s.to_str())
                    .is_some_and(|n| n.to_ascii_lowercase().ends_with(".appimage")),
                "downloaded path should keep .AppImage extension: {}",
                path.display()
            );
            let meta = crate::appimage::inspect_appimage(&path)
                .unwrap_or_else(|e| panic!("inspect {}: {e}", path.display()));
            assert_eq!(meta.name, expected_name, "for asset {asset_name}");
            assert_eq!(meta.slug, expected_slug, "for asset {asset_name}");
        }
    }
}
