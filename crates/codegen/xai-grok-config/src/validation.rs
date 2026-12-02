//! Requirements layers and fail-closed enforcement.

use std::path::{Path, PathBuf};

use crate::env_bool;
use crate::loader::{apply_version_overrides_with_registered, load_toml_file};
use crate::paths::{system_config_dir, user_grok_home};
use crate::version_overrides::{VersionOverrideError, apply_version_overrides};

/// `requirements.toml` key for strict (fail-closed) enforcement.
const FAIL_CLOSED_KEY: &str = "fail_closed";

/// Parse result for `fail_closed`. `Invalid` = key present but not a bool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailClosedFlag {
    True,
    False,
    Invalid,
}

impl FailClosedFlag {
    fn is_enabled(self) -> bool {
        matches!(self, Self::True)
    }
}

fn fail_closed_flag_status_from_value(requirements: &toml::Value) -> FailClosedFlag {
    match requirements.get(FAIL_CLOSED_KEY) {
        None => FailClosedFlag::False,
        Some(val) => match val.as_bool() {
            Some(true) => FailClosedFlag::True,
            Some(false) => FailClosedFlag::False,
            None => FailClosedFlag::Invalid,
        },
    }
}

/// `fail_closed` from a requirements table; a non-bool warns once and is treated as false.
fn fail_closed_flag(requirements: &toml::Value) -> bool {
    let status = fail_closed_flag_status_from_value(requirements);
    if matches!(status, FailClosedFlag::Invalid) {
        static WARN_ONCE: std::sync::Once = std::sync::Once::new();
        WARN_ONCE.call_once(|| {
            tracing::warn!(
                "requirements fail_closed is present but not a boolean \
                 (e.g. fail_closed = \"true\"); treating as false - use fail_closed = true"
            );
        });
    }
    status.is_enabled()
}

/// Env override for [`FAIL_CLOSED_KEY`]; only applies to `requirements.toml`.
/// The name shares the `GROK_MANAGED_CONFIG_URL` prefix.
pub(crate) const FAIL_CLOSED_ENV: &str = "GROK_MANAGED_CONFIG_FAIL_CLOSED";

/// Where a requirements layer came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequirementsSource {
    File(PathBuf),
}

impl RequirementsSource {
    /// The display and provenance label for this requirements layer.
    pub fn label(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::File(p) => p.to_string_lossy(),
        }
    }
}

/// One requirements layer: the parsed TOML and where it came from.
#[derive(Debug, Clone)]
pub struct RequirementsLayer {
    pub value: toml::Value,
    pub source: RequirementsSource,
    /// `true` means the root-owned system layer.
    /// Security decisions must trust this flag, not re-derive it from the source, which is `GROK_HOME`-influenced and could carry `..`.
    pub is_system: bool,
}

/// All loaded requirements layers in apply order (user first, system last).
/// Use when you need per-layer source attribution; otherwise use [`load_merged_requirements`].
pub fn requirements_layers() -> Vec<RequirementsLayer> {
    let mut out = Vec::new();
    if let Some(user_path) = user_grok_home().map(|g| g.join("requirements.toml"))
        && let Some(value) = load_requirements_layer(&user_path)
    {
        out.push(RequirementsLayer {
            value,
            source: RequirementsSource::File(user_path),
            is_system: false,
        });
    }
    if let Some(dir) = system_config_dir() {
        let sys_path = dir.join("requirements.toml");
        if let Some(value) = load_requirements_layer(&sys_path) {
            out.push(RequirementsLayer {
                value,
                source: RequirementsSource::File(sys_path),
                is_system: true,
            });
        }
    }
    out
}

/// User and system requirements deep-merged; system wins on conflict.
/// Use for read-only consumers so user pins can't bypass system policy.
pub fn load_merged_requirements() -> Option<toml::Value> {
    let mut iter = requirements_layers().into_iter();
    let mut merged = iter.next()?.value;
    for layer in iter {
        crate::loader::deep_merge_toml(&mut merged, &layer.value);
    }
    Some(merged)
}

pub(crate) fn load_requirements() -> Option<toml::Value> {
    load_user_requirements(user_grok_home().as_deref())
}

/// User requirements layer from `<home>/requirements.toml`, or `None` with no resolvable user home (rather than reading a cwd-relative `.grok`).
fn load_user_requirements(home: Option<&Path>) -> Option<toml::Value> {
    load_requirements_layer(&home?.join("requirements.toml"))
}

pub(crate) fn load_system_requirements() -> Option<toml::Value> {
    let dir = system_config_dir()?;
    load_requirements_layer(&dir.join("requirements.toml"))
}

/// Soft-fails on errors; fail-closed enforcement lives in [`validate_requirements`].
pub(crate) fn load_requirements_layer(path: &Path) -> Option<toml::Value> {
    let v = match load_toml_file(path) {
        Ok(v) if v.as_table().is_some_and(|t| !t.is_empty()) => v,
        _ => return None,
    };
    normalize_requirements_value(v, &path.display().to_string())
}

/// Strip `fail_closed` and apply `[[version_overrides]]` for a parsed requirements layer (file or MDM), so every source is normalized identically.
/// Returns `None` (skip the layer) when version_overrides are invalid for this build.
pub(crate) fn normalize_requirements_value(
    mut v: toml::Value,
    source: &str,
) -> Option<toml::Value> {
    if let Some(table) = v.as_table_mut() {
        table.remove(FAIL_CLOSED_KEY);
    }
    if let Err(e) = apply_version_overrides_with_registered(&mut v) {
        tracing::error!(
            source = %source,
            error = %e,
            "requirements rejected: invalid version_overrides; admin policy NOT applied"
        );
        return None;
    }
    Some(v)
}

/// Errors from validating requirements layers at startup.
#[derive(Debug, thiserror::Error)]
pub enum RequirementsError {
    #[error(
        "requirements at {} has invalid version_overrides under fail_closed: {source}",
        path.display()
    )]
    InvalidVersionOverrides {
        path: PathBuf,
        #[source]
        source: VersionOverrideError,
    },
    #[error(
        "OS sandboxing ([sandbox].profile in requirements.toml) is not supported in mlx-agent."
    )]
    UnsupportedSandboxProfile { path: PathBuf, profile: String },
}

/// Validates a single requirements layer: fail-closed `[[version_overrides]]` and unsupported
/// `[sandbox].profile` pins.
/// Re-reads the file independently from [`load_requirements_layer`]; sharing the parse would couple the loader and validator APIs for little gain.
#[cfg(test)]
pub(crate) fn validate_requirements_layer(path: &Path) -> Result<(), RequirementsError> {
    if let Some(v) = validate_and_normalize_layer(path)? {
        validate_sandbox_requirement(&v, path)?;
    }
    Ok(())
}

fn validate_and_normalize_layer(path: &Path) -> Result<Option<toml::Value>, RequirementsError> {
    let Ok(v) = load_toml_file(path) else {
        return Ok(None);
    };
    validate_and_normalize_value(v, &RequirementsSource::File(path.to_path_buf()))
}

/// Fail-closed `[[version_overrides]]` validation for a parsed requirements layer (file or MDM).
/// Reads `fail_closed` before applying overrides so a broken patch can't disable enforcement mid-load.
/// `source` is the provenance label in the error.
fn validate_and_normalize_value(
    mut v: toml::Value,
    source: &RequirementsSource,
) -> Result<Option<toml::Value>, RequirementsError> {
    if v.as_table().is_none_or(|t| t.is_empty()) {
        return Ok(None);
    }
    let fail_closed = resolve_fail_closed_mode(&v);
    if let Ok(version) = xai_grok_version::installed_semver()
        && let Err(e) = apply_version_overrides(&mut v, &version)
    {
        if fail_closed {
            return Err(RequirementsError::InvalidVersionOverrides {
                path: PathBuf::from(source.label().as_ref()),
                source: e,
            });
        }
        return Ok(None);
    }
    Ok(Some(v))
}

fn validate_sandbox_requirement(
    effective: &toml::Value,
    path: &Path,
) -> Result<(), RequirementsError> {
    let parsed = crate::RequirementsToml::from_value(effective);
    if let Some(profile) = parsed.unsupported_sandbox_profile() {
        return Err(RequirementsError::UnsupportedSandboxProfile {
            path: path.to_path_buf(),
            profile: profile.to_owned(),
        });
    }
    Ok(())
}

/// Validates all requirements layers (user and system files).
/// Call once at startup from the binary's `main()`; exit on `Err`.
pub fn validate_requirements() -> Result<(), RequirementsError> {
    let user_path = user_grok_home().map(|g| g.join("requirements.toml"));
    let system_path = system_config_dir().map(|d| d.join("requirements.toml"));
    validate_requirements_from_paths(user_path.as_deref(), system_path.as_deref())
}

fn validate_requirements_from_paths(
    user_path: Option<&Path>,
    system_path: Option<&Path>,
) -> Result<(), RequirementsError> {
    let mut merged: Option<(toml::Value, PathBuf)> = None;
    for path in [user_path, system_path].into_iter().flatten() {
        if let Some(layer) = validate_and_normalize_layer(path)? {
            let path_buf = path.to_path_buf();
            match &mut merged {
                Some((base, deciding_path)) => {
                    if layer
                        .get("sandbox")
                        .and_then(|s| s.get("profile"))
                        .is_some()
                    {
                        *deciding_path = path_buf;
                    }
                    crate::loader::deep_merge_toml(base, &layer);
                }
                None => merged = Some((layer, path_buf)),
            }
        }
    }
    if let Some((effective, path)) = merged {
        validate_sandbox_requirement(&effective, &path)?;
    }
    Ok(())
}

/// Validate the user requirements layer if a user home resolves; otherwise a no-op (no cwd-relative `.grok/requirements.toml` is read or enforced).
#[cfg(test)]
fn validate_user_requirements(home: Option<&Path>) -> Result<(), RequirementsError> {
    match home {
        Some(g) => validate_requirements_layer(&g.join("requirements.toml")),
        None => Ok(()),
    }
}

/// `fail_closed` for [`validate_requirements`]'s version check.
/// The admin file flag is authoritative; the env can only TIGHTEN it (force-on), never loosen.
fn resolve_fail_closed_mode(requirements: &toml::Value) -> bool {
    fail_closed_flag(requirements) || env_bool(FAIL_CLOSED_ENV) == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Even with `fail_closed = true` in the file: enforcement is `validate_requirements`, not the loader.
    #[test]
    fn load_requirements_layer_soft_fails_on_invalid_version_overrides() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("grok-vo-soft-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("requirements.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"
fail_closed = true
[[version_overrides]]
minimum_version = "not-a-version"
[version_overrides.features]
telemetry = true
"#
        )
        .unwrap();

        assert!(load_requirements_layer(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn validate_requirements_layer_errs_on_fail_closed_violation() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("grok-vo-validate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("requirements.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"
fail_closed = true
[[version_overrides]]
minimum_version = "not-a-version"
"#
        )
        .unwrap();

        let err = validate_requirements_layer(&path).unwrap_err();
        assert!(matches!(
            err,
            RequirementsError::InvalidVersionOverrides { .. }
        ));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn validate_requirements_layer_ok_without_fail_closed() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("grok-vo-soft2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("requirements.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(
            f,
            r#"
[[version_overrides]]
minimum_version = "not-a-version"
"#
        )
        .unwrap();

        assert!(validate_requirements_layer(&path).is_ok());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn fail_closed_env_can_tighten_but_not_loosen() {
        // SAFETY: process-global env mutation, restored before return.
        let off: toml::Value = toml::from_str("fail_closed = false\n").unwrap();
        let on: toml::Value = toml::from_str("fail_closed = true\n").unwrap();
        let prior = std::env::var(FAIL_CLOSED_ENV).ok();

        // env=1 force-enables even when the file is off (tighten is allowed).
        unsafe { std::env::set_var(FAIL_CLOSED_ENV, "1") };
        assert!(resolve_fail_closed_mode(&off));
        assert!(resolve_fail_closed_mode(&on));

        // env=0 must NOT disable an admin's fail_closed=true (no local bypass).
        unsafe { std::env::set_var(FAIL_CLOSED_ENV, "0") };
        assert!(
            resolve_fail_closed_mode(&on),
            "a local env must not loosen admin fail_closed"
        );
        assert!(!resolve_fail_closed_mode(&off));

        // Unset: the admin file flag governs
        unsafe { std::env::remove_var(FAIL_CLOSED_ENV) };
        assert!(resolve_fail_closed_mode(&on));
        assert!(!resolve_fail_closed_mode(&off));

        unsafe {
            match prior {
                Some(p) => std::env::set_var(FAIL_CLOSED_ENV, p),
                None => std::env::remove_var(FAIL_CLOSED_ENV),
            }
        }
    }

    #[test]
    fn fail_closed_flag_reads_the_opt_in() {
        let flag = |s: &str| fail_closed_flag(&toml::from_str::<toml::Value>(s).unwrap());
        assert!(flag("fail_closed = true\n"));
        assert!(!flag("fail_closed = false\n"));
        assert!(!flag("[features]\ntelemetry = true\n"));
        assert!(!flag("fail_closed = \"yes\"\n"));
        assert!(!flag(""));
    }

    #[test]
    fn fail_closed_key_is_stripped_from_returned_layer() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("grok-vo-strip-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("requirements.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "fail_closed = true\n[features]\ntelemetry = true\n").unwrap();

        let result = load_requirements_layer(&path).unwrap();
        assert!(
            result.get(FAIL_CLOSED_KEY).is_none(),
            "fail_closed must not leak into the returned config"
        );
        assert_eq!(
            result
                .get("features")
                .and_then(|f| f.get("telemetry"))
                .and_then(toml::Value::as_bool),
            Some(true)
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn load_user_requirements_is_none_without_user_home() {
        // No resolvable user home means no user requirements (no cwd-relative read)
        assert!(load_user_requirements(None).is_none());
    }

    #[test]
    fn load_user_requirements_reads_layer_when_home_present() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("grok-req-load-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = std::fs::File::create(dir.join("requirements.toml")).unwrap();
        writeln!(f, "[features]\ntelemetry = true\n").unwrap();

        let v = load_user_requirements(Some(&dir)).expect("layer present");
        assert_eq!(
            v.get("features")
                .and_then(|f| f.get("telemetry"))
                .and_then(toml::Value::as_bool),
            Some(true)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_user_requirements_ok_without_user_home() {
        // No user home means nothing to validate, no error
        assert!(validate_user_requirements(None).is_ok());
    }

    #[test]
    fn validate_user_requirements_errs_on_fail_closed_violation() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("grok-req-validate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut f = std::fs::File::create(dir.join("requirements.toml")).unwrap();
        writeln!(
            f,
            r#"
fail_closed = true
[[version_overrides]]
minimum_version = "not-a-version"
"#
        )
        .unwrap();

        let err = validate_user_requirements(Some(&dir)).unwrap_err();
        assert!(matches!(
            err,
            RequirementsError::InvalidVersionOverrides { .. }
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_requirements_layer_fails_closed_on_enforcing_sandbox_profile() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!(
            "grok-req-sandbox-strict-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("requirements.toml");

        for profile in ["strict", "workspace", " read-only "] {
            let mut f = std::fs::File::create(&path).unwrap();
            writeln!(f, "[sandbox]\nprofile = \"{profile}\"\n").unwrap();

            let err = validate_requirements_layer(&path)
                .expect_err("non-off [sandbox].profile must fail closed");
            assert!(
                matches!(
                    err,
                    RequirementsError::UnsupportedSandboxProfile { ref profile, .. }
                        if !profile.is_empty()
                ),
                "unexpected error for {profile:?}: {err:?}"
            );
            assert_eq!(
                err.to_string(),
                "OS sandboxing ([sandbox].profile in requirements.toml) is not supported in mlx-agent."
            );
        }

        for content in [
            "",
            "[features]\ntelemetry = true\n",
            "[sandbox]\nprofile = \"\"\n",
            "[sandbox]\nprofile = \"   \"\n",
            "[sandbox]\nprofile = \"off\"\n",
            "[sandbox]\nprofile = \" none \"\n",
        ] {
            let mut f = std::fs::File::create(&path).unwrap();
            f.write_all(content.as_bytes()).unwrap();
            validate_requirements_layer(&path)
                .unwrap_or_else(|e| panic!("expected ok for {content:?}, got {e}"));
        }

        // Case-sensitive legacy custom profile names like "OFF" must fail closed.
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"[sandbox]\nprofile = \"OFF\"\n").unwrap();
        assert!(matches!(
            validate_requirements_layer(&path),
            Err(RequirementsError::UnsupportedSandboxProfile { ref profile, .. }) if profile == "OFF"
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_requirements_from_paths_honors_system_override_and_version_overrides() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!(
            "grok-req-sandbox-layers-{}",
            std::process::id()
        ));
        let user_dir = dir.join("user");
        let sys_dir = dir.join("sys");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&sys_dir).unwrap();
        let user_path = user_dir.join("requirements.toml");
        let sys_path = sys_dir.join("requirements.toml");

        // User off + system strict => fails closed.
        std::fs::File::create(&user_path)
            .unwrap()
            .write_all(b"[sandbox]\nprofile = \"off\"\n")
            .unwrap();
        std::fs::File::create(&sys_path)
            .unwrap()
            .write_all(b"[sandbox]\nprofile = \"strict\"\n")
            .unwrap();
        let err = validate_requirements_from_paths(Some(&user_path), Some(&sys_path))
            .expect_err("system strict must override user off and fail closed");
        assert!(matches!(
            err,
            RequirementsError::UnsupportedSandboxProfile { ref path, ref profile }
                if path == &sys_path && profile == "strict"
        ));

        // User strict + system off => system override wins and succeeds.
        std::fs::File::create(&user_path)
            .unwrap()
            .write_all(b"[sandbox]\nprofile = \"strict\"\n")
            .unwrap();
        std::fs::File::create(&sys_path)
            .unwrap()
            .write_all(b"[sandbox]\nprofile = \"off\"\n")
            .unwrap();
        validate_requirements_from_paths(Some(&user_path), Some(&sys_path))
            .expect("system off overrides user strict");

        // User strict + system without [sandbox] => still fails closed.
        std::fs::File::create(&sys_path)
            .unwrap()
            .write_all(b"[features]\ntelemetry = true\n")
            .unwrap();
        let err = validate_requirements_from_paths(Some(&user_path), Some(&sys_path))
            .expect_err("user strict without system sandbox override must fail closed");
        assert!(matches!(
            err,
            RequirementsError::UnsupportedSandboxProfile { ref path, ref profile }
                if path == &user_path && profile == "strict"
        ));

        // [[version_overrides]] pinning [sandbox].profile = "strict" => fails closed.
        std::fs::File::create(&user_path)
            .unwrap()
            .write_all(
                b"[[version_overrides]]\nminimum_version = \"0.0.0\"\n[version_overrides.sandbox]\nprofile = \"strict\"\n",
            )
            .unwrap();
        let err = validate_requirements_from_paths(Some(&user_path), None)
            .expect_err("version_overrides sandbox pin must fail closed");
        assert!(matches!(
            err,
            RequirementsError::UnsupportedSandboxProfile { ref profile, .. } if profile == "strict"
        ));

        // User strict + system off WITH malformed version_overrides (fail_closed=false) =>
        // rejected system layer is discarded (matching load_merged_requirements), so user strict fails closed.
        std::fs::File::create(&user_path)
            .unwrap()
            .write_all(b"[sandbox]\nprofile = \"strict\"\n")
            .unwrap();
        std::fs::File::create(&sys_path)
            .unwrap()
            .write_all(
                b"[sandbox]\nprofile = \"off\"\n[[version_overrides]]\nminimum_version = \"not-a-semver\"\n",
            )
            .unwrap();
        let err = validate_requirements_from_paths(Some(&user_path), Some(&sys_path))
            .expect_err("rejected system layer must not mask user strict pin");
        assert!(matches!(
            err,
            RequirementsError::UnsupportedSandboxProfile { ref path, ref profile }
                if path == &user_path && profile == "strict"
        ));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
