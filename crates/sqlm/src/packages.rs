use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rowan::TextRange;
use serde::{Deserialize, Serialize};

use crate::config::{DependencySpec, ProjectConfig, load_config};
use crate::diagnostic::{Diagnostic, Severity};

pub const LOCKFILE_VERSION: u32 = 1;
pub const DEFAULT_REGISTRY_URL: &str = "https://github.com/mostlind/sqlm-packages";
pub const REGISTRY_ENV_VAR: &str = "SQLM_REGISTRY_URL";

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RegistryPackage {
    pub name: String,
    pub git: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub dialects: Vec<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Return the configured package registry URL (`SQLM_REGISTRY_URL` or the default GitHub repo).
pub fn default_registry_url() -> String {
    std::env::var(REGISTRY_ENV_VAR)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_REGISTRY_URL.to_string())
}

/// Returns true when `spec` is a bare registry package name (e.g. `sqlm-test-lib`)
/// rather than a git URL or filesystem path.
pub fn is_registry_package_name(spec: &str) -> bool {
    !spec.is_empty()
        && spec.as_bytes()[0].is_ascii_lowercase()
        && spec
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchPolicy {
    /// Automatically resolve tags, fetch missing commits, and write/update `sqlm.lock`.
    AutoFetch,
    /// Never hit the network or modify `sqlm.lock`; read only from the local cache.
    CacheOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lockfile {
    pub version: u32,
    #[serde(default, rename = "package")]
    pub packages: Vec<LockPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockPackage {
    pub name: String,
    pub version: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
}

impl LockPackage {
    pub fn short_commit(&self) -> Option<&str> {
        self.commit
            .as_deref()
            .map(|c| &c[..c.len().min(8)])
    }

    pub fn dep_ref(&self) -> String {
        match self.short_commit() {
            Some(short) => format!("{} {} {}", self.name, self.version, short),
            None => format!("{} {} {}", self.name, self.version, self.source),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SyncResult {
    /// Maps `(canonical_parent_root, dep_key)` -> canonical local directory for git dependencies.
    pub git_dep_dirs: HashMap<(PathBuf, String), PathBuf>,
    /// Set of canonical package directories that came from git (cannot declare `path` deps).
    pub git_package_roots: HashSet<PathBuf>,
    /// Resulting lockfile entries (sorted).
    pub packages: Vec<LockPackage>,
    /// Whether `sqlm.lock` was created or updated.
    pub lockfile_written: bool,
}

pub fn normalize_git_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

pub fn packages_cache_dir() -> PathBuf {
    if let Ok(v) = std::env::var("SQLM_CACHE_DIR") {
        if !v.trim().is_empty() {
            return PathBuf::from(v).join("packages");
        }
    }
    if let Ok(v) = std::env::var("XDG_CACHE_HOME") {
        if !v.trim().is_empty() {
            return PathBuf::from(v).join("sqlm").join("packages");
        }
    }
    if let Ok(home) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        if !home.trim().is_empty() {
            return PathBuf::from(home)
                .join(".cache")
                .join("sqlm")
                .join("packages");
        }
    }
    std::env::temp_dir().join("sqlm-cache").join("packages")
}

pub fn parse_lockfile(src: &str) -> Result<Lockfile, String> {
    let lock: Lockfile = toml::from_str(src).map_err(|e| format!("sqlm.lock: {e}"))?;
    if lock.version != LOCKFILE_VERSION {
        return Err(format!(
            "sqlm.lock: unsupported lockfile version {} (expected {})",
            lock.version, LOCKFILE_VERSION
        ));
    }
    Ok(lock)
}

pub fn load_lockfile(path: &Path) -> Result<Option<Lockfile>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let content = std::fs::read_to_string(path)
        .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    parse_lockfile(&content).map(Some)
}

pub fn render_lockfile(lock: &Lockfile) -> Result<String, String> {
    let mut normalized = lock.clone();
    for pkg in &mut normalized.packages {
        pkg.dependencies.sort();
        pkg.dependencies.dedup();
    }
    normalized.packages.sort_by(|a, b| {
        (
            &a.name,
            &a.version,
            a.commit.as_deref().unwrap_or(""),
            &a.source,
        )
            .cmp(&(
                &b.name,
                &b.version,
                b.commit.as_deref().unwrap_or(""),
                &b.source,
            ))
    });
    let body = toml::to_string_pretty(&normalized)
        .map_err(|e| format!("Failed to serialize sqlm.lock: {e}"))?;
    Ok(format!("# sqlm.lock (generated; commit it)\n{body}"))
}

pub fn write_lockfile(path: &Path, lock: &Lockfile) -> Result<bool, String> {
    let rendered = render_lockfile(lock)?;
    if let Ok(existing) = std::fs::read_to_string(path) {
        if existing == rendered {
            return Ok(false);
        }
    }
    std::fs::write(path, rendered)
        .map_err(|e| format!("Failed to write '{}': {e}", path.display()))?;
    Ok(true)
}

/// Compute the deterministic content hash of a package tree:
/// SHA-256 over `sqlm.toml` plus every `.sqlm` file in the package tree,
/// sorted by POSIX relative path. Each file contributes:
/// `rel_path_bytes || 0x00 || u64_be(len) || lf_normalized_bytes`.
pub fn compute_content_hash(dir: &Path) -> Result<String, String> {
    let mut rel_files: Vec<(String, PathBuf)> = Vec::new();
    collect_hashed_files(dir, dir, &mut rel_files)?;
    rel_files.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));

    let mut hasher = Sha256::new();
    for (rel_posix, abs_path) in rel_files {
        let raw = std::fs::read(&abs_path)
            .map_err(|e| format!("Failed to read '{}' for hashing: {e}", abs_path.display()))?;
        let normalized = normalize_lf(&raw);
        hasher.update(rel_posix.as_bytes());
        hasher.update(&[0u8]);
        hasher.update(&(normalized.len() as u64).to_be_bytes());
        hasher.update(&normalized);
    }

    Ok(format!("sha256-{}", hasher.finalize_hex()))
}

fn collect_hashed_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir)
        .map_err(|e| format!("Failed to read directory '{}': {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("Failed to read directory entry: {e}"))?;
        let path = entry.path();
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        let file_type = entry
            .file_type()
            .map_err(|e| format!("Failed to inspect '{}': {e}", path.display()))?;
        if file_type.is_dir() {
            if name_str == ".git" {
                continue;
            }
            collect_hashed_files(root, &path, out)?;
        } else if file_type.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|e| format!("Failed to compute relative path: {e}"))?;
            let rel_posix = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let is_root_manifest = rel_posix == "sqlm.toml";
            let is_sqlm = path.extension().and_then(|e| e.to_str()) == Some("sqlm");
            if is_root_manifest || is_sqlm {
                out.push((rel_posix, path));
            }
        }
    }
    Ok(())
}

fn normalize_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn github_owner_repo(url: &str) -> Option<(String, String)> {
    let trimmed = normalize_git_url(url);
    let rest = trimmed
        .strip_prefix("https://github.com/")
        .or_else(|| trimmed.strip_prefix("http://github.com/"))?;
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let (owner, repo) = rest.split_once('/')?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

pub fn resolve_tag_commit(url: &str, tag: &str) -> Result<String, String> {
    let ref_direct = format!("refs/tags/{tag}");
    let ref_peeled = format!("refs/tags/{tag}^{{}}");
    let output = Command::new("git")
        .args(["ls-remote", "--", url, &ref_direct, &ref_peeled])
        .output()
        .map_err(|e| format!("Failed to run 'git ls-remote' for '{url}': {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!(
            "Failed to query git remote '{url}' for tag '{tag}': {stderr}"
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut direct_sha: Option<String> = None;
    let mut peeled_sha: Option<String> = None;

    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let (Some(sha), Some(r)) = (parts.next(), parts.next()) else {
            continue;
        };
        if r == ref_peeled {
            peeled_sha = Some(sha.to_string());
        } else if r == ref_direct {
            direct_sha = Some(sha.to_string());
        }
    }

    peeled_sha
        .or(direct_sha)
        .ok_or_else(|| format!("Tag not found: tag '{tag}' not found in '{url}'"))
}

fn try_github_tarball(url: &str, commit: &str, tmp_dir: &Path) -> Result<bool, String> {
    let Some((owner, repo)) = github_owner_repo(url) else {
        return Ok(false);
    };

    let tarball_path = tmp_dir.with_extension("tar.gz");
    let token = std::env::var("GITHUB_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty());

    let mut curl = Command::new("curl");
    curl.args(["-fsSL", "--output"]).arg(&tarball_path);
    if let Some(tok) = token {
        curl.args([
            "-H",
            &format!("Authorization: Bearer {tok}"),
            "-H",
            "Accept: application/vnd.github+json",
            &format!("https://api.github.com/repos/{owner}/{repo}/tarball/{commit}"),
        ]);
    } else {
        curl.arg(format!(
            "https://github.com/{owner}/{repo}/archive/{commit}.tar.gz"
        ));
    }

    let Ok(curl_out) = curl.output() else {
        let _ = std::fs::remove_file(&tarball_path);
        return Ok(false);
    };
    if !curl_out.status.success() {
        let _ = std::fs::remove_file(&tarball_path);
        return Ok(false);
    }

    std::fs::create_dir_all(tmp_dir)
        .map_err(|e| format!("Failed to create '{}': {e}", tmp_dir.display()))?;

    let tar_out = Command::new("tar")
        .args(["-xzf"])
        .arg(&tarball_path)
        .args(["--strip-components=1", "-C"])
        .arg(tmp_dir)
        .output();
    let _ = std::fs::remove_file(&tarball_path);

    match tar_out {
        Ok(out) if out.status.success() => Ok(true),
        _ => {
            let _ = std::fs::remove_dir_all(tmp_dir);
            Ok(false)
        }
    }
}

fn fetch_via_git(url: &str, tag: Option<&str>, commit: &str, tmp_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(tmp_dir)
        .map_err(|e| format!("Failed to create '{}': {e}", tmp_dir.display()))?;

    let run_git = |args: &[&str]| -> Result<std::process::Output, String> {
        Command::new("git")
            .arg("-C")
            .arg(tmp_dir)
            .args(args)
            .output()
            .map_err(|e| format!("Failed to run git: {e}"))
    };

    let init = run_git(&["init", "-q"])?;
    if !init.status.success() {
        return Err(format!(
            "git init failed: {}",
            String::from_utf8_lossy(&init.stderr).trim()
        ));
    }
    let add_remote = run_git(&["remote", "add", "origin", url])?;
    if !add_remote.status.success() {
        return Err(format!(
            "git remote add failed: {}",
            String::from_utf8_lossy(&add_remote.stderr).trim()
        ));
    }

    // 1. Try direct shallow fetch by commit SHA (works on GitHub and modern git servers).
    let fetch_sha = run_git(&["fetch", "-q", "--depth", "1", "origin", commit])?;
    let mut have_commit = fetch_sha.status.success();

    // 2. Fallback: shallow fetch by tag if provided and resolves to the exact commit.
    if !have_commit {
        if let Some(t) = tag {
            let refspec = format!("refs/tags/{t}");
            let fetch_tag = run_git(&["fetch", "-q", "--depth", "1", "origin", &refspec])?;
            if fetch_tag.status.success() {
                if let Ok(rev) = run_git(&["rev-parse", "FETCH_HEAD^{commit}"]) {
                    if rev.status.success()
                        && String::from_utf8_lossy(&rev.stdout).trim() == commit
                    {
                        have_commit = true;
                    }
                }
            }
        }
    }

    // 3. Last-resort fallback: fetch all refs/commits (handles deleted/moved tags on servers
    //    without uploadpack.allowReachableSHA1InWant, including local file:// repos).
    if !have_commit {
        let fetch_all = run_git(&["fetch", "-q", "origin"])?;
        if !fetch_all.status.success() {
            return Err(format!(
                "Failed to fetch commit '{commit}' from '{url}': {}",
                String::from_utf8_lossy(&fetch_all.stderr).trim()
            ));
        }
    }

    let checkout = run_git(&["checkout", "-q", commit])?;
    if !checkout.status.success() {
        return Err(format!(
            "Failed to checkout commit '{commit}' from '{url}': {}",
            String::from_utf8_lossy(&checkout.stderr).trim()
        ));
    }

    let head = run_git(&["rev-parse", "HEAD"])?;
    let actual_head = String::from_utf8_lossy(&head.stdout).trim().to_string();
    if !head.status.success() || actual_head != commit {
        return Err(format!(
            "Checked out commit mismatch for '{url}': expected '{commit}', got '{actual_head}'"
        ));
    }

    let git_dir = tmp_dir.join(".git");
    if git_dir.exists() {
        let _ = std::fs::remove_dir_all(&git_dir);
    }

    Ok(())
}

pub fn fetch_commit_to_cache(
    url: &str,
    tag: Option<&str>,
    commit: &str,
    cache_root: &Path,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(cache_root)
        .map_err(|e| format!("Failed to create cache dir '{}': {e}", cache_root.display()))?;

    let dest = cache_root.join(commit);
    if dest.join("sqlm.toml").is_file() {
        return Ok(dest.canonicalize().unwrap_or(dest));
    }

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = cache_root.join(format!("{commit}.tmp.{}.{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let fetched_via_tarball = try_github_tarball(url, commit, &tmp_dir)?;
    if !fetched_via_tarball {
        if let Err(e) = fetch_via_git(url, tag, commit, &tmp_dir) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(e);
        }
    }

    // Atomically move temp dir into cache slot.
    if let Err(rename_err) = std::fs::rename(&tmp_dir, &dest) {
        if dest.join("sqlm.toml").is_file() {
            let _ = std::fs::remove_dir_all(&tmp_dir);
        } else {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(format!(
                "Failed to move fetched package into cache '{}': {rename_err}",
                dest.display()
            ));
        }
    }

    Ok(dest.canonicalize().unwrap_or(dest))
}

struct SyncState {
    root_dir: PathBuf,
    root_dialect: String,
    cache_root: PathBuf,
    policy: FetchPolicy,
    existing_lock: Option<Lockfile>,
    lock_by_ref: HashMap<String, LockPackage>,
    git_dep_dirs: HashMap<(PathBuf, String), PathBuf>,
    git_package_roots: HashSet<PathBuf>,
    recorded_packages: BTreeMap<String, LockPackage>,
    visiting: Vec<String>,
    diagnostics: Vec<Diagnostic>,
}

impl SyncState {
    fn find_locked_git(
        &self,
        name: &str,
        norm_source: &str,
        tag: &str,
        parent_locked_refs: Option<&[String]>,
    ) -> Option<LockPackage> {
        if let Some(refs) = parent_locked_refs {
            for r in refs {
                if let Some(pkg) = self.lock_by_ref.get(r) {
                    if pkg.name == name
                        && pkg.source == norm_source
                        && pkg.tag.as_deref() == Some(tag)
                    {
                        return Some(pkg.clone());
                    }
                }
            }
            return None;
        }
        let lock = self.existing_lock.as_ref()?;
        lock.packages
            .iter()
            .find(|p| p.name == name && p.source == norm_source && p.tag.as_deref() == Some(tag))
            .cloned()
    }

    fn sync_deps(
        &mut self,
        parent_root: &Path,
        parent_is_git: bool,
        parent_name: &str,
        deps: &BTreeMap<String, DependencySpec>,
        parent_locked_refs: Option<&[String]>,
    ) -> Vec<String> {
        let mut dep_refs = Vec::new();
        let parent_manifest = parent_root.join("sqlm.toml");

        for (dep_key, spec) in deps {
            match spec {
                DependencySpec::Path { path } => {
                    if parent_is_git {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Path dependency in a git package: git package '{parent_name}' cannot declare path dependency '{dep_key}'"
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        continue;
                    }
                    let raw_dir = if path.is_absolute() {
                        path.clone()
                    } else {
                        parent_root.join(path)
                    };
                    let Ok(canon_dir) = raw_dir.canonicalize() else {
                        // Resolver emits the path-not-found diagnostic.
                        continue;
                    };
                    if canon_dir.starts_with(&self.root_dir) {
                        // Resolver emits the inside-project diagnostic.
                        continue;
                    }
                    let manifest_path = canon_dir.join("sqlm.toml");
                    let Ok(dep_cfg) = load_config(&manifest_path) else {
                        continue;
                    };
                    let Some(meta) = dep_cfg.package.clone() else {
                        continue;
                    };
                    if meta.name != *dep_key {
                        continue;
                    }
                    let visit_key = format!("path:{}", canon_dir.display());
                    if self.visiting.contains(&visit_key) {
                        continue;
                    }

                    let source_str = format!("path+{}", path.display());
                    self.visiting.push(visit_key.clone());
                    let child_refs =
                        self.sync_deps(&canon_dir, false, dep_key, &dep_cfg.dependencies, None);
                    self.visiting.pop();

                    let entry = LockPackage {
                        name: meta.name.clone(),
                        version: meta.version.clone(),
                        source: source_str,
                        tag: None,
                        commit: None,
                        hash: None,
                        dependencies: child_refs,
                    };
                    let r = entry.dep_ref();
                    self.recorded_packages.entry(r.clone()).or_insert(entry);
                    dep_refs.push(r);
                }
                DependencySpec::Git { git, tag } => {
                    let norm_url = normalize_git_url(git);
                    let source_str = format!("git+{norm_url}");
                    let locked =
                        self.find_locked_git(dep_key, &source_str, tag, parent_locked_refs);

                    let (commit, expected_hash, locked_child_refs) = match locked {
                        Some(lp) => {
                            let Some(c) = lp.commit.clone() else {
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        format!(
                                            "Lockfile entry for git package '{dep_key}' is missing 'commit'"
                                        ),
                                        TextRange::default(),
                                    )
                                    .with_path(self.root_dir.join("sqlm.lock")),
                                );
                                continue;
                            };
                            (c, lp.hash.clone(), Some(lp.dependencies.clone()))
                        }
                        None => match self.policy {
                            FetchPolicy::CacheOnly => {
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        format!(
                                            "Git dependency '{dep_key}' ({git} @ {tag}) is not downloaded locally; run 'sqlm sync' to fetch it"
                                        ),
                                        TextRange::default(),
                                    )
                                    .with_path(parent_manifest.clone()),
                                );
                                continue;
                            }
                            FetchPolicy::AutoFetch => match resolve_tag_commit(&norm_url, tag) {
                                Ok(c) => (c, None, None),
                                Err(msg) => {
                                    self.diagnostics.push(
                                        Diagnostic::error(msg, TextRange::default())
                                            .with_path(parent_manifest.clone()),
                                    );
                                    continue;
                                }
                            },
                        },
                    };

                    let expected_dir = self.cache_root.join(&commit);
                    let pkg_dir = if expected_dir.join("sqlm.toml").is_file() {
                        expected_dir.canonicalize().unwrap_or(expected_dir)
                    } else {
                        match self.policy {
                            FetchPolicy::CacheOnly => {
                                let short = &commit[..commit.len().min(8)];
                                self.diagnostics.push(
                                    Diagnostic::error(
                                        format!(
                                            "Git dependency '{dep_key}' ({short}) is not in the local cache; run 'sqlm sync' to fetch it"
                                        ),
                                        TextRange::default(),
                                    )
                                    .with_path(parent_manifest.clone()),
                                );
                                continue;
                            }
                            FetchPolicy::AutoFetch => {
                                match fetch_commit_to_cache(
                                    &norm_url,
                                    Some(tag),
                                    &commit,
                                    &self.cache_root,
                                ) {
                                    Ok(dir) => dir,
                                    Err(msg) => {
                                        self.diagnostics.push(
                                            Diagnostic::error(msg, TextRange::default())
                                                .with_path(parent_manifest.clone()),
                                        );
                                        continue;
                                    }
                                }
                            }
                        }
                    };

                    let actual_hash = match compute_content_hash(&pkg_dir) {
                        Ok(h) => h,
                        Err(msg) => {
                            self.diagnostics.push(
                                Diagnostic::error(msg, TextRange::default())
                                    .with_path(parent_manifest.clone()),
                            );
                            continue;
                        }
                    };

                    if let Some(ref exp_hash) = expected_hash {
                        if &actual_hash != exp_hash {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    format!(
                                        "Hash mismatch for package '{dep_key}' ({commit}): expected '{exp_hash}', got '{actual_hash}'"
                                    ),
                                    TextRange::default(),
                                )
                                .with_path(self.root_dir.join("sqlm.lock")),
                            );
                            continue;
                        }
                    }

                    let manifest_path = pkg_dir.join("sqlm.toml");
                    if !manifest_path.is_file() {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Not a package: git dependency '{dep_key}' ({commit}) has no sqlm.toml"
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        continue;
                    }

                    let dep_cfg = match load_config(&manifest_path) {
                        Ok(c) => c,
                        Err(msg) => {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    format!("Invalid manifest for dependency '{dep_key}': {msg}"),
                                    TextRange::default(),
                                )
                                .with_path(manifest_path),
                            );
                            continue;
                        }
                    };

                    let Some(meta) = dep_cfg.package.clone() else {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Not a package: git dependency '{dep_key}' has no [package] section in sqlm.toml"
                                ),
                                TextRange::default(),
                            )
                            .with_path(manifest_path),
                        );
                        continue;
                    };

                    if meta.name != *dep_key {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Name mismatch: dependency key is '{dep_key}' but manifest declares name '{}'",
                                    meta.name
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        continue;
                    }

                    if !meta.dialects.contains(&self.root_dialect) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Dialect not supported: package '{dep_key}' does not support '{}' (supports: {})",
                                    self.root_dialect,
                                    meta.dialects.join(", ")
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        continue;
                    }

                    let visit_key = format!("git:{commit}");
                    if self.visiting.contains(&visit_key) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!("Dependency cycle detected involving git package '{dep_key}'"),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        continue;
                    }

                    self.git_dep_dirs
                        .insert((parent_root.to_path_buf(), dep_key.clone()), pkg_dir.clone());
                    self.git_package_roots.insert(pkg_dir.clone());

                    self.visiting.push(visit_key);
                    let child_refs = self.sync_deps(
                        &pkg_dir,
                        true,
                        dep_key,
                        &dep_cfg.dependencies,
                        locked_child_refs.as_deref(),
                    );
                    self.visiting.pop();

                    let entry = LockPackage {
                        name: meta.name.clone(),
                        version: meta.version.clone(),
                        source: source_str,
                        tag: Some(tag.clone()),
                        commit: Some(commit),
                        hash: Some(actual_hash),
                        dependencies: child_refs,
                    };
                    let r = entry.dep_ref();
                    self.recorded_packages.entry(r.clone()).or_insert(entry);
                    dep_refs.push(r);
                }
            }
        }

        dep_refs
    }
}

pub fn sync_project(
    cfg: &ProjectConfig,
    policy: FetchPolicy,
) -> (SyncResult, Vec<Diagnostic>) {
    sync_project_with_cache(cfg, policy, &packages_cache_dir())
}

pub fn sync_project_with_cache(
    cfg: &ProjectConfig,
    policy: FetchPolicy,
    cache_root: &Path,
) -> (SyncResult, Vec<Diagnostic>) {
    let root_dir = cfg.root.canonicalize().unwrap_or_else(|_| cfg.root.clone());
    let lock_path = root_dir.join("sqlm.lock");

    let mut diagnostics = Vec::new();
    let existing_lock = match load_lockfile(&lock_path) {
        Ok(l) => l,
        Err(msg) => {
            diagnostics.push(Diagnostic::error(msg, TextRange::default()).with_path(lock_path.clone()));
            return (SyncResult::default(), diagnostics);
        }
    };

    let mut lock_by_ref = HashMap::new();
    if let Some(ref lock) = existing_lock {
        for pkg in &lock.packages {
            lock_by_ref.insert(pkg.dep_ref(), pkg.clone());
        }
    }

    let mut state = SyncState {
        root_dir: root_dir.clone(),
        root_dialect: cfg.dialect.clone(),
        cache_root: cache_root.to_path_buf(),
        policy,
        existing_lock,
        lock_by_ref,
        git_dep_dirs: HashMap::new(),
        git_package_roots: HashSet::new(),
        recorded_packages: BTreeMap::new(),
        visiting: Vec::new(),
        diagnostics,
    };

    let root_name = cfg
        .package
        .as_ref()
        .map(|p| p.name.as_str())
        .unwrap_or("<root>");
    state.sync_deps(&root_dir, false, root_name, &cfg.dependencies, None);

    let has_errors = state
        .diagnostics
        .iter()
        .any(|d| d.severity == Severity::Error);
    let packages: Vec<LockPackage> = state.recorded_packages.into_values().collect();
    let has_git_packages = packages.iter().any(|p| p.commit.is_some());

    let mut lockfile_written = false;
    if policy == FetchPolicy::AutoFetch
        && !has_errors
        && (has_git_packages || lock_path.is_file())
    {
        let new_lock = Lockfile {
            version: LOCKFILE_VERSION,
            packages: packages.clone(),
        };
        match write_lockfile(&lock_path, &new_lock) {
            Ok(written) => lockfile_written = written,
            Err(msg) => {
                state.diagnostics.push(
                    Diagnostic::error(msg, TextRange::default()).with_path(lock_path),
                );
            }
        }
    }

    (
        SyncResult {
            git_dep_dirs: state.git_dep_dirs,
            git_package_roots: state.git_package_roots,
            packages,
            lockfile_written,
        },
        state.diagnostics,
    )
}

// =============================================================================
// Manifest editing and CLI package operations (add / remove / update)
// =============================================================================

#[derive(Debug, Clone)]
pub struct AddDepResult {
    pub name: String,
    pub version: String,
    pub spec_summary: String,
    pub unsafe_imports: Vec<PathBuf>,
    pub sync: SyncResult,
}

#[derive(Debug, Clone)]
pub struct UpdateDepResult {
    pub name: String,
    pub old_tag: String,
    pub new_tag: String,
    pub version: String,
    pub unsafe_imports: Vec<PathBuf>,
    pub sync: SyncResult,
}

#[derive(Debug, Clone)]
pub struct RemoveDepResult {
    pub name: String,
    pub sync: SyncResult,
}

fn format_toml_key(key: &str) -> String {
    if key
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_string()
    } else {
        format!("\"{}\"", key.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn toml_quote_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn line_dep_key(line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    let (lhs, _) = trimmed.split_once('=')?;
    let lhs = lhs.trim();
    if lhs.len() >= 2 && lhs.starts_with('"') && lhs.ends_with('"') {
        Some(lhs[1..lhs.len() - 1].to_string())
    } else if lhs.len() >= 2 && lhs.starts_with('\'') && lhs.ends_with('\'') {
        Some(lhs[1..lhs.len() - 1].to_string())
    } else {
        Some(lhs.to_string())
    }
}

/// Insert or replace `<dep_key> = <value_toml>` under `[dependencies]` in `sqlm.toml`,
/// preserving surrounding formatting and comments.
pub fn upsert_manifest_dependency(
    manifest_path: &Path,
    dep_key: &str,
    value_toml: &str,
) -> Result<(), String> {
    let content = std::fs::read_to_string(manifest_path)
        .map_err(|e| format!("Failed to read '{}': {e}", manifest_path.display()))?;
    let entry_line = format!("{} = {value_toml}", format_toml_key(dep_key));

    let lines: Vec<&str> = content.lines().collect();
    let mut deps_header_idx: Option<usize> = None;
    let mut deps_end_idx: usize = lines.len();
    let mut existing_idx: Option<usize> = None;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed == "[dependencies]" {
            deps_header_idx = Some(idx);
            continue;
        }
        if deps_header_idx.is_some() {
            if trimmed.starts_with('[') {
                deps_end_idx = idx;
                break;
            }
            if line_dep_key(line).as_deref() == Some(dep_key) {
                existing_idx = Some(idx);
            }
        }
    }

    let mut out_lines: Vec<String> = lines.iter().map(|s| (*s).to_string()).collect();
    if let Some(ei) = existing_idx {
        out_lines[ei] = entry_line;
    } else if let Some(hi) = deps_header_idx {
        // Insert before trailing blank lines at the end of `[dependencies]`
        let mut insert_at = deps_end_idx;
        while insert_at > hi + 1 && out_lines[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }
        out_lines.insert(insert_at, entry_line);
    } else {
        if !out_lines.is_empty() && !out_lines.last().unwrap().trim().is_empty() {
            out_lines.push(String::new());
        }
        out_lines.push("[dependencies]".to_string());
        out_lines.push(entry_line);
    }

    let mut rendered = out_lines.join("\n");
    rendered.push('\n');
    std::fs::write(manifest_path, rendered)
        .map_err(|e| format!("Failed to write '{}': {e}", manifest_path.display()))
}

/// Remove `<dep_key>` from `[dependencies]` in `sqlm.toml`. Returns `Ok(true)` if removed.
pub fn remove_manifest_dependency(manifest_path: &Path, dep_key: &str) -> Result<bool, String> {
    let content = std::fs::read_to_string(manifest_path)
        .map_err(|e| format!("Failed to read '{}': {e}", manifest_path.display()))?;

    let mut in_deps = false;
    let mut removed = false;
    let mut out_lines: Vec<&str> = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[dependencies]" {
            in_deps = true;
            out_lines.push(line);
            continue;
        }
        if in_deps && trimmed.starts_with('[') {
            in_deps = false;
        }
        if in_deps && line_dep_key(line).as_deref() == Some(dep_key) {
            removed = true;
            continue;
        }
        out_lines.push(line);
    }

    if removed {
        let mut rendered = out_lines.join("\n");
        rendered.push('\n');
        std::fs::write(manifest_path, rendered)
            .map_err(|e| format!("Failed to write '{}': {e}", manifest_path.display()))?;
    }
    Ok(removed)
}

/// Scan `.sqlm` files inside a package directory for explicit `from 'pg/unsafe' import ...` statements.
pub fn detect_unsafe_imports_in_package(pkg_dir: &Path) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    fn walk(dir: &Path, hits: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.is_dir() {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if matches!(name, ".git" | "target" | "node_modules") {
                    continue;
                }
                walk(&p, hits);
            } else if p.extension().is_some_and(|e| e == "sqlm") {
                if let Ok(src) = std::fs::read_to_string(&p) {
                    let parsed = crate::parser::parse_sqlm(&src);
                    let (module, _) = crate::ast::lower_module(&parsed.syntax, p.clone(), src);
                    if module.imports.iter().any(|imp| imp.source == "pg/unsafe") {
                        hits.push(p);
                    }
                }
            }
        }
    }
    walk(pkg_dir, &mut hits);
    hits
}

/// Add a git dependency (`sqlm add <git-url> --tag <tag>`) to `sqlm.toml`, fetch it,
/// validate it, and update `sqlm.lock`.
pub fn add_git_dependency_with_cache(
    manifest_path: &Path,
    git_url: &str,
    tag: &str,
    cache_root: &Path,
) -> Result<(AddDepResult, Vec<Diagnostic>), Vec<Diagnostic>> {
    let manifest_canon = manifest_path
        .canonicalize()
        .unwrap_or_else(|_| manifest_path.to_path_buf());
    let original_toml = std::fs::read_to_string(&manifest_canon).map_err(|e| {
        vec![Diagnostic::error(
            format!("Failed to read '{}': {e}", manifest_canon.display()),
            TextRange::default(),
        )]
    })?;

    let commit = resolve_tag_commit(git_url, tag).map_err(|msg| {
        vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
    })?;
    let pkg_dir = fetch_commit_to_cache(git_url, Some(tag), &commit, cache_root).map_err(|msg| {
        vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
    })?;

    let dep_manifest = pkg_dir.join("sqlm.toml");
    let dep_cfg = load_config(&dep_manifest).map_err(|msg| {
        vec![Diagnostic::error(
            format!("Not a package: failed to read sqlm.toml in '{git_url}' @ '{tag}': {msg}"),
            TextRange::default(),
        )]
    })?;
    let meta = dep_cfg.package.ok_or_else(|| {
        vec![Diagnostic::error(
            format!("Not a package: '{git_url}' @ '{tag}' has no [package] section in sqlm.toml"),
            TextRange::default(),
        )]
    })?;

    let value_toml = format!(
        "{{ git = {}, tag = {} }}",
        toml_quote_str(git_url),
        toml_quote_str(tag)
    );
    upsert_manifest_dependency(&manifest_canon, &meta.name, &value_toml).map_err(|msg| {
        vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
    })?;

    let new_cfg = match load_config(&manifest_canon) {
        Ok(c) => c,
        Err(msg) => {
            let _ = std::fs::write(&manifest_canon, &original_toml);
            return Err(vec![
                Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon),
            ]);
        }
    };

    let (sync, diags) = sync_project_with_cache(&new_cfg, FetchPolicy::AutoFetch, cache_root);
    if diags.iter().any(|d| d.severity == Severity::Error) {
        let _ = std::fs::write(&manifest_canon, &original_toml);
        return Err(diags);
    }

    let unsafe_imports = detect_unsafe_imports_in_package(&pkg_dir);
    Ok((
        AddDepResult {
            name: meta.name,
            version: meta.version,
            spec_summary: format!("{git_url} @ {tag}"),
            unsafe_imports,
            sync,
        },
        diags,
    ))
}

/// Add a local path dependency (`sqlm add --path <dir>`) to `sqlm.toml` and sync.
pub fn add_path_dependency_with_cache(
    manifest_path: &Path,
    rel_or_abs_path: &str,
    cache_root: &Path,
) -> Result<(AddDepResult, Vec<Diagnostic>), Vec<Diagnostic>> {
    let manifest_canon = manifest_path
        .canonicalize()
        .unwrap_or_else(|_| manifest_path.to_path_buf());
    let root_dir = manifest_canon
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let original_toml = std::fs::read_to_string(&manifest_canon).map_err(|e| {
        vec![Diagnostic::error(
            format!("Failed to read '{}': {e}", manifest_canon.display()),
            TextRange::default(),
        )]
    })?;

    let raw_dir = Path::new(rel_or_abs_path);
    let abs_dir = if raw_dir.is_absolute() {
        raw_dir.to_path_buf()
    } else {
        root_dir.join(raw_dir)
    };
    let canon_dir = abs_dir.canonicalize().map_err(|_| {
        vec![Diagnostic::error(
            format!("Path dependency not found at '{rel_or_abs_path}'"),
            TextRange::default(),
        )]
    })?;
    let dep_cfg = load_config(&canon_dir.join("sqlm.toml")).map_err(|msg| {
        vec![Diagnostic::error(
            format!("Not a package at '{rel_or_abs_path}': {msg}"),
            TextRange::default(),
        )]
    })?;
    let meta = dep_cfg.package.ok_or_else(|| {
        vec![Diagnostic::error(
            format!("Not a package: '{rel_or_abs_path}' has no [package] section in sqlm.toml"),
            TextRange::default(),
        )]
    })?;

    let value_toml = format!("{{ path = {} }}", toml_quote_str(rel_or_abs_path));
    upsert_manifest_dependency(&manifest_canon, &meta.name, &value_toml).map_err(|msg| {
        vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
    })?;

    let new_cfg = match load_config(&manifest_canon) {
        Ok(c) => c,
        Err(msg) => {
            let _ = std::fs::write(&manifest_canon, &original_toml);
            return Err(vec![
                Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon),
            ]);
        }
    };

    let (sync, diags) = sync_project_with_cache(&new_cfg, FetchPolicy::AutoFetch, cache_root);
    if diags.iter().any(|d| d.severity == Severity::Error) {
        let _ = std::fs::write(&manifest_canon, &original_toml);
        return Err(diags);
    }

    let unsafe_imports = detect_unsafe_imports_in_package(&canon_dir);
    Ok((
        AddDepResult {
            name: meta.name,
            version: meta.version,
            spec_summary: format!("path {rel_or_abs_path}"),
            unsafe_imports,
            sync,
        },
        diags,
    ))
}

/// Remove a dependency (`sqlm remove <name>`) from `sqlm.toml` and prune unused entries from `sqlm.lock`.
pub fn remove_dependency_with_cache(
    manifest_path: &Path,
    dep_name: &str,
    cache_root: &Path,
) -> Result<(RemoveDepResult, Vec<Diagnostic>), Vec<Diagnostic>> {
    let manifest_canon = manifest_path
        .canonicalize()
        .unwrap_or_else(|_| manifest_path.to_path_buf());
    let original_toml = std::fs::read_to_string(&manifest_canon).map_err(|e| {
        vec![Diagnostic::error(
            format!("Failed to read '{}': {e}", manifest_canon.display()),
            TextRange::default(),
        )]
    })?;

    let removed = remove_manifest_dependency(&manifest_canon, dep_name).map_err(|msg| {
        vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
    })?;
    if !removed {
        return Err(vec![
            Diagnostic::error(
                format!("Dependency '{dep_name}' is not listed in [dependencies]"),
                TextRange::default(),
            )
            .with_path(manifest_canon),
        ]);
    }

    let new_cfg = match load_config(&manifest_canon) {
        Ok(c) => c,
        Err(msg) => {
            let _ = std::fs::write(&manifest_canon, &original_toml);
            return Err(vec![
                Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon),
            ]);
        }
    };

    let (sync, diags) = sync_project_with_cache(&new_cfg, FetchPolicy::AutoFetch, cache_root);
    if diags.iter().any(|d| d.severity == Severity::Error) {
        let _ = std::fs::write(&manifest_canon, &original_toml);
        return Err(diags);
    }

    Ok((
        RemoveDepResult {
            name: dep_name.to_string(),
            sync,
        },
        diags,
    ))
}

/// Update one git dependency's tag (`sqlm update <name> --tag <tag>`) and relock `sqlm.lock`.
pub fn update_dependency_with_cache(
    manifest_path: &Path,
    dep_name: &str,
    new_tag: &str,
    cache_root: &Path,
) -> Result<(UpdateDepResult, Vec<Diagnostic>), Vec<Diagnostic>> {
    let manifest_canon = manifest_path
        .canonicalize()
        .unwrap_or_else(|_| manifest_path.to_path_buf());
    let original_toml = std::fs::read_to_string(&manifest_canon).map_err(|e| {
        vec![Diagnostic::error(
            format!("Failed to read '{}': {e}", manifest_canon.display()),
            TextRange::default(),
        )]
    })?;
    let cfg = load_config(&manifest_canon).map_err(|msg| {
        vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
    })?;

    let (git_url, old_tag) = match cfg.dependencies.get(dep_name) {
        Some(DependencySpec::Git { git, tag }) => (git.clone(), tag.clone()),
        Some(DependencySpec::Path { .. }) => {
            return Err(vec![
                Diagnostic::error(
                    format!("Dependency '{dep_name}' is a local path dependency, not a git dependency"),
                    TextRange::default(),
                )
                .with_path(manifest_canon),
            ]);
        }
        None => {
            return Err(vec![
                Diagnostic::error(
                    format!("Dependency '{dep_name}' is not listed in [dependencies]"),
                    TextRange::default(),
                )
                .with_path(manifest_canon),
            ]);
        }
    };

    let value_toml = format!(
        "{{ git = {}, tag = {} }}",
        toml_quote_str(&git_url),
        toml_quote_str(new_tag)
    );
    upsert_manifest_dependency(&manifest_canon, dep_name, &value_toml).map_err(|msg| {
        vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
    })?;

    let new_cfg = match load_config(&manifest_canon) {
        Ok(c) => c,
        Err(msg) => {
            let _ = std::fs::write(&manifest_canon, &original_toml);
            return Err(vec![
                Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon),
            ]);
        }
    };

    let (sync, diags) = sync_project_with_cache(&new_cfg, FetchPolicy::AutoFetch, cache_root);
    if diags.iter().any(|d| d.severity == Severity::Error) {
        let _ = std::fs::write(&manifest_canon, &original_toml);
        return Err(diags);
    }

    let root_canon = new_cfg
        .root
        .canonicalize()
        .unwrap_or_else(|_| new_cfg.root.clone());
    let pkg_dir = sync
        .git_dep_dirs
        .get(&(root_canon, dep_name.to_string()))
        .cloned();
    let version = sync
        .packages
        .iter()
        .find(|p| p.name == dep_name && p.tag.as_deref() == Some(new_tag))
        .map(|p| p.version.clone())
        .unwrap_or_else(|| "unknown".to_string());
    let unsafe_imports = pkg_dir
        .as_deref()
        .map(detect_unsafe_imports_in_package)
        .unwrap_or_default();

    Ok((
        UpdateDepResult {
            name: dep_name.to_string(),
            old_tag,
            new_tag: new_tag.to_string(),
            version,
            unsafe_imports,
            sync,
        },
        diags,
    ))
}

// =============================================================================
// Package registry lookup & latest semver tag resolution
// =============================================================================

fn parse_semver_tag(tag: &str) -> Option<(u64, u64, u64, bool, String)> {
    let rest = tag.strip_prefix('v')?;
    let (core, pre) = match rest.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (rest, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((
        major,
        minor,
        patch,
        pre.is_none(),
        pre.unwrap_or("").to_string(),
    ))
}

fn select_latest_semver_tag<'a>(tags: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut parsed: Vec<((u64, u64, u64, bool, String), &str)> = tags
        .into_iter()
        .filter_map(|t| parse_semver_tag(t).map(|k| (k, t)))
        .collect();
    if parsed.is_empty() {
        return None;
    }
    // Prefer stable releases over prereleases when any stable tag exists.
    let has_stable = parsed.iter().any(|(k, _)| k.3);
    if has_stable {
        parsed.retain(|(k, _)| k.3);
    }
    parsed.sort_by(|a, b| a.0.cmp(&b.0));
    parsed.last().map(|(_, tag)| (*tag).to_string())
}

/// Query a git remote for its tags and return the highest semver `v*` tag.
pub fn resolve_latest_semver_tag(url: &str) -> Result<String, String> {
    let output = Command::new("git")
        .args(["ls-remote", "--tags", "--refs", "--", url])
        .output()
        .map_err(|e| format!("Failed to run 'git ls-remote' for '{url}': {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("Failed to query tags from '{url}': {stderr}"));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let tags: Vec<&str> = stdout
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let _sha = parts.next()?;
            let r = parts.next()?;
            r.strip_prefix("refs/tags/")
        })
        .collect();

    select_latest_semver_tag(tags).ok_or_else(|| {
        format!(
            "No semver release tags (vX.Y.Z) found in '{url}'; pass --tag <tag> explicitly"
        )
    })
}

/// Resolve the latest semver `v*` tag for an existing git dependency in `sqlm.toml`.
pub fn resolve_latest_tag_for_dependency(
    manifest_path: &Path,
    dep_name: &str,
) -> Result<String, Vec<Diagnostic>> {
    let manifest_canon = manifest_path
        .canonicalize()
        .unwrap_or_else(|_| manifest_path.to_path_buf());
    let cfg = load_config(&manifest_canon).map_err(|msg| {
        vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
    })?;
    match cfg.dependencies.get(dep_name) {
        Some(DependencySpec::Git { git, .. }) => resolve_latest_semver_tag(git).map_err(|msg| {
            vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon)]
        }),
        Some(DependencySpec::Path { .. }) => Err(vec![
            Diagnostic::error(
                format!("Dependency '{dep_name}' is a local path dependency, not a git dependency"),
                TextRange::default(),
            )
            .with_path(manifest_canon),
        ]),
        None => Err(vec![
            Diagnostic::error(
                format!("Dependency '{dep_name}' is not listed in [dependencies]"),
                TextRange::default(),
            )
            .with_path(manifest_canon),
        ]),
    }
}

fn try_github_raw_registry(name: &str, registry_url: &str) -> Result<Option<String>, String> {
    let Some((owner, repo)) = github_owner_repo(registry_url) else {
        return Ok(None);
    };
    let raw_url = format!(
        "https://raw.githubusercontent.com/{owner}/{repo}/HEAD/packages/{name}/package.toml"
    );
    let token = std::env::var("GITHUB_TOKEN")
        .ok()
        .filter(|t| !t.trim().is_empty());

    let mut curl = Command::new("curl");
    curl.args(["-sSL", "-w", "\n%{http_code}"]);
    if let Some(tok) = token {
        curl.args(["-H", &format!("Authorization: Bearer {tok}")]);
    }
    curl.arg(&raw_url);

    let Ok(out) = curl.output() else {
        return Ok(None);
    };
    if !out.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Some((body, code_str)) = text.rsplit_once('\n') else {
        return Ok(None);
    };
    match code_str.trim() {
        "200" => Ok(Some(body.to_string())),
        // On 404 or any other status (e.g. private repo, CDN lag, or missing entry),
        // fall back to the authoritative git checkout so credentials work and errors are accurate.
        _ => Ok(None),
    }
}

fn fetch_registry_git_checkout(registry_url: &str, cache_root: &Path) -> Result<PathBuf, String> {
    let mut hasher = Sha256::new();
    hasher.update(registry_url.as_bytes());
    let slug = hasher.finalize_hex();
    let reg_dir = cache_root.join("_registry").join(&slug[..16]);

    if reg_dir.join(".git").exists() {
        let fetch = Command::new("git")
            .arg("-C")
            .arg(&reg_dir)
            .args(["fetch", "-q", "--depth", "1", "origin"])
            .output()
            .map_err(|e| format!("Failed to run git fetch for registry '{registry_url}': {e}"))?;
        if fetch.status.success() {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&reg_dir)
                .args(["reset", "-q", "--hard", "FETCH_HEAD"])
                .output();
            return Ok(reg_dir);
        }
        // If cached repo became broken, remove and re-clone below.
        let _ = std::fs::remove_dir_all(&reg_dir);
    }

    if let Some(parent) = reg_dir.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create '{}': {e}", parent.display()))?;
    }

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_dir = reg_dir.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);

    let clone = Command::new("git")
        .args(["clone", "-q", "--depth", "1", "--", registry_url])
        .arg(&tmp_dir)
        .output()
        .map_err(|e| format!("Failed to clone registry '{registry_url}': {e}"))?;
    if !clone.status.success() {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let stderr = String::from_utf8_lossy(&clone.stderr).trim().to_string();
        return Err(format!(
            "Failed to clone registry '{registry_url}': {stderr}"
        ));
    }

    if let Err(err) = std::fs::rename(&tmp_dir, &reg_dir) {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        if !reg_dir.join(".git").exists() {
            return Err(format!(
                "Failed to cache registry checkout '{}': {err}",
                reg_dir.display()
            ));
        }
    }
    Ok(reg_dir)
}

/// Look up `packages/<name>/package.toml` in a `sqlm-packages` registry.
///
/// `registry_url` may be a GitHub HTTPS URL (fetched via raw GitHub with git fallback),
/// any git repository URL (`https://`, `git@`, `file://`), or a local directory path.
pub fn lookup_registry_package(
    name: &str,
    registry_url: &str,
    cache_root: &Path,
) -> Result<RegistryPackage, String> {
    if !is_registry_package_name(name) {
        return Err(format!(
            "Invalid package name '{name}' (expected lowercase letters, digits, and hyphens)"
        ));
    }

    let raw_toml = if Path::new(registry_url).join("packages").is_dir() {
        let path = Path::new(registry_url)
            .join("packages")
            .join(name)
            .join("package.toml");
        if !path.is_file() {
            return Err(format!(
                "Package '{name}' not found in registry '{registry_url}'"
            ));
        }
        std::fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?
    } else if let Some(body) = try_github_raw_registry(name, registry_url)? {
        body
    } else {
        let reg_dir = fetch_registry_git_checkout(registry_url, cache_root)?;
        let path = reg_dir.join("packages").join(name).join("package.toml");
        if !path.is_file() {
            return Err(format!(
                "Package '{name}' not found in registry '{registry_url}'"
            ));
        }
        std::fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?
    };

    let pkg: RegistryPackage = toml::from_str(&raw_toml).map_err(|e| {
        format!("Invalid package.toml for '{name}' in registry '{registry_url}': {e}")
    })?;
    if pkg.name != name {
        return Err(format!(
            "Registry entry mismatch: expected package '{name}', found '{}'",
            pkg.name
        ));
    }
    if pkg.git.trim().is_empty() {
        return Err(format!(
            "Registry entry for '{name}' is missing a 'git' URL"
        ));
    }
    Ok(pkg)
}

/// Resolve `<name>` from a `sqlm-packages` registry, pick the requested (or latest semver)
/// tag, add the resolved git dependency to `sqlm.toml`, and update `sqlm.lock`.
pub fn add_registry_dependency_with_cache(
    manifest_path: &Path,
    name: &str,
    tag: Option<&str>,
    registry_url: &str,
    cache_root: &Path,
) -> Result<(AddDepResult, Vec<Diagnostic>), Vec<Diagnostic>> {
    let manifest_canon = manifest_path
        .canonicalize()
        .unwrap_or_else(|_| manifest_path.to_path_buf());
    let original_toml = std::fs::read_to_string(&manifest_canon).map_err(|e| {
        vec![Diagnostic::error(
            format!("Failed to read '{}': {e}", manifest_canon.display()),
            TextRange::default(),
        )]
    })?;
    let pkg = lookup_registry_package(name, registry_url, cache_root).map_err(|msg| {
        vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
    })?;

    let resolved_tag = match tag {
        Some(t) => t.to_string(),
        None => resolve_latest_semver_tag(&pkg.git).map_err(|msg| {
            vec![Diagnostic::error(msg, TextRange::default()).with_path(manifest_canon.clone())]
        })?,
    };

    let (res, diags) =
        add_git_dependency_with_cache(&manifest_canon, &pkg.git, &resolved_tag, cache_root)?;
    if res.name != name {
        let _ = std::fs::write(&manifest_canon, &original_toml);
        return Err(vec![
            Diagnostic::error(
                format!(
                    "Registry entry '{name}' points to '{}', whose sqlm.toml declares name '{}'",
                    pkg.git, res.name
                ),
                TextRange::default(),
            )
            .with_path(manifest_canon),
        ]);
    }
    Ok((res, diags))
}

// =============================================================================
// Minimal zero-dependency FIPS 180-4 SHA-256
// =============================================================================

struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            if data.len() < need {
                self.buf[self.buf_len..self.buf_len + data.len()].copy_from_slice(data);
                self.buf_len += data.len();
                return;
            }
            self.buf[self.buf_len..64].copy_from_slice(&data[..need]);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
            data = &data[need..];
        }
        while data.len() >= 64 {
            let block: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let total_bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            for b in &mut self.buf[self.buf_len..64] {
                *b = 0;
            }
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        for b in &mut self.buf[self.buf_len..56] {
            *b = 0;
        }
        self.buf[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut hex = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{word:08x}");
        }
        hex
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_nist_vectors() {
        let hash = |s: &str| {
            let mut h = Sha256::new();
            h.update(s.as_bytes());
            h.finalize_hex()
        };
        assert_eq!(
            hash(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hash("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn content_hash_lf_normalization_and_non_sqlm_ignored() {
        let dir1 = std::env::temp_dir().join(format!("sqlm_hash1_{}", std::process::id()));
        let dir2 = std::env::temp_dir().join(format!("sqlm_hash2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir1);
        let _ = std::fs::remove_dir_all(&dir2);
        std::fs::create_dir_all(dir1.join("src")).unwrap();
        std::fs::create_dir_all(dir2.join("src")).unwrap();

        std::fs::write(dir1.join("sqlm.toml"), "[package]\nname = \"a\"\n").unwrap();
        std::fs::write(dir1.join("src/lib.sqlm"), "export fn f() as (select 1);\n").unwrap();
        std::fs::write(dir1.join("README.md"), "hello\n").unwrap();

        // CRLF line endings + different README must hash identically.
        std::fs::write(dir2.join("sqlm.toml"), "[package]\r\nname = \"a\"\r\n").unwrap();
        std::fs::write(
            dir2.join("src/lib.sqlm"),
            "export fn f() as (select 1);\r\n",
        )
        .unwrap();
        std::fs::write(dir2.join("README.md"), "completely different readme\n").unwrap();

        let h1 = compute_content_hash(&dir1).unwrap();
        let h2 = compute_content_hash(&dir2).unwrap();
        assert!(h1.starts_with("sha256-"), "{h1}");
        assert_eq!(h1, h2);

        // Changing a .sqlm file changes the hash.
        std::fs::write(dir2.join("src/lib.sqlm"), "export fn f() as (select 2);\n").unwrap();
        let h3 = compute_content_hash(&dir2).unwrap();
        assert_ne!(h1, h3);

        let _ = std::fs::remove_dir_all(&dir1);
        let _ = std::fs::remove_dir_all(&dir2);
    }

    #[test]
    fn github_url_parsing() {
        assert_eq!(
            github_owner_repo("https://github.com/mostlind/sqlm_utils"),
            Some(("mostlind".to_string(), "sqlm_utils".to_string()))
        );
        assert_eq!(
            github_owner_repo("https://github.com/mostlind/sqlm_utils.git/"),
            Some(("mostlind".to_string(), "sqlm_utils".to_string()))
        );
        assert_eq!(github_owner_repo("git@github.com:mostlind/sqlm_utils.git"), None);
        assert_eq!(github_owner_repo("https://gitlab.com/a/b"), None);
    }

    #[test]
    fn registry_package_name_validation() {
        assert!(is_registry_package_name("sqlm-test-lib"));
        assert!(is_registry_package_name("sqlm-utils"));
        assert!(is_registry_package_name("a1"));
        assert!(!is_registry_package_name(""));
        assert!(!is_registry_package_name("1abc"));
        assert!(!is_registry_package_name("SQLM"));
        assert!(!is_registry_package_name("../escape"));
        assert!(!is_registry_package_name("https://github.com/mostlind/sqlm-test-lib"));
        assert!(!is_registry_package_name("git@github.com:mostlind/sqlm-test-lib.git"));
        assert!(!is_registry_package_name("./local-pkg"));
    }

    #[test]
    fn semver_tag_selection() {
        assert_eq!(
            select_latest_semver_tag(["v0.1.0", "v0.2.0", "v0.10.0", "v0.9.9", "latest"]),
            Some("v0.10.0".to_string())
        );
        assert_eq!(
            select_latest_semver_tag(["v0.1.0", "v0.2.0-rc.1", "v0.2.0"]),
            Some("v0.2.0".to_string())
        );
        // Prefers stable over a higher prerelease
        assert_eq!(
            select_latest_semver_tag(["v0.1.0", "v0.2.0-rc.1"]),
            Some("v0.1.0".to_string())
        );
        // Falls back to prerelease when no stable tags exist
        assert_eq!(
            select_latest_semver_tag(["v0.1.0-alpha.1", "v0.1.0-beta.1"]),
            Some("v0.1.0-beta.1".to_string())
        );
        assert_eq!(select_latest_semver_tag(["latest", "main"]), None);
    }

    #[test]
    fn registry_lookup_and_add_auto_latest_tag() {
        let base = std::env::temp_dir().join(format!(
            "sqlm_reg_test_{}_{}",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&base);
        let pkg_repo = base.join("demo-pkg");
        let reg_repo = base.join("sqlm-packages");
        let app_dir = base.join("app");
        let cache_dir = base.join("cache");
        std::fs::create_dir_all(pkg_repo.join("src")).unwrap();
        std::fs::create_dir_all(reg_repo.join("packages/demo-pkg")).unwrap();
        std::fs::create_dir_all(app_dir.join("src")).unwrap();

        let git = |dir: &Path, args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };

        // Build demo-pkg git repo with tags v0.1.0 and v0.2.0
        std::fs::write(
            pkg_repo.join("sqlm.toml"),
            "[package]\nname = \"demo-pkg\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n\n[package.exports]\n\".\" = \"src/lib.sqlm\"\n",
        )
        .unwrap();
        std::fs::write(
            pkg_repo.join("src/lib.sqlm"),
            "export fn one() as (select 1 as n);\n",
        )
        .unwrap();
        git(&pkg_repo, &["init", "-q", "-b", "main"]);
        git(&pkg_repo, &["add", "."]);
        git(&pkg_repo, &["commit", "-q", "-m", "v0.1.0"]);
        git(&pkg_repo, &["tag", "v0.1.0"]);

        std::fs::write(
            pkg_repo.join("sqlm.toml"),
            "[package]\nname = \"demo-pkg\"\nversion = \"0.2.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n\n[package.exports]\n\".\" = \"src/lib.sqlm\"\n",
        )
        .unwrap();
        git(&pkg_repo, &["add", "."]);
        git(&pkg_repo, &["commit", "-q", "-m", "v0.2.0"]);
        git(&pkg_repo, &["tag", "v0.2.0"]);

        let pkg_url = format!("file://{}", pkg_repo.display());

        // Build sqlm-packages registry git repo
        std::fs::write(
            reg_repo.join("packages/demo-pkg/package.toml"),
            format!(
                "name = \"demo-pkg\"\ngit = \"{pkg_url}\"\ndescription = \"Demo\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n"
            ),
        )
        .unwrap();
        git(&reg_repo, &["init", "-q", "-b", "main"]);
        git(&reg_repo, &["add", "."]);
        git(&reg_repo, &["commit", "-q", "-m", "add demo-pkg"]);

        let reg_url = format!("file://{}", reg_repo.display());

        // 1. Lookup via file:// git clone
        let found = lookup_registry_package("demo-pkg", &reg_url, &cache_dir).unwrap();
        assert_eq!(found.name, "demo-pkg");
        assert_eq!(found.git, pkg_url);

        // 2. Lookup missing package produces clear error
        let missing_err = lookup_registry_package("no-such-pkg", &reg_url, &cache_dir).unwrap_err();
        assert!(missing_err.contains("not found in registry"), "{missing_err}");

        // 3. Add with explicit --tag v0.1.0 via registry, then resolve latest tag -> v0.2.0
        let manifest = app_dir.join("sqlm.toml");
        std::fs::write(
            &manifest,
            "schema = \".sqlm/schema.sql\"\ndialect = \"postgres\"\nsources = [\"src\"]\n",
        )
        .unwrap();
        let (added_old, diags) = add_registry_dependency_with_cache(
            &manifest,
            "demo-pkg",
            Some("v0.1.0"),
            &reg_url,
            &cache_dir,
        )
        .unwrap();
        assert!(diags.is_empty(), "{diags:?}");
        assert_eq!(added_old.version, "0.1.0");
        assert_eq!(
            resolve_latest_tag_for_dependency(&manifest, "demo-pkg").unwrap(),
            "v0.2.0"
        );

        // 4. Add without --tag auto-selects v0.2.0
        let (added_latest, diags2) =
            add_registry_dependency_with_cache(&manifest, "demo-pkg", None, &reg_url, &cache_dir)
                .unwrap();
        assert!(diags2.is_empty(), "{diags2:?}");
        assert_eq!(added_latest.version, "0.2.0");
        let manifest_text = std::fs::read_to_string(&manifest).unwrap();
        assert!(manifest_text.contains("tag = \"v0.2.0\""), "{manifest_text}");

        let _ = std::fs::remove_dir_all(&base);
    }
}
