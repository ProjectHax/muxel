//! Exact provider session bindings that must survive an in-process `/resume`.

use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::hash_map::DefaultHasher;
use std::ffi::OsString;
use std::hash::{Hash as _, Hasher as _};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

use muxel_core::muse::HOOK_FLAG as MUSE_HOOK_FLAG;
const MUSE_BINDING_DIR: &str = "provider-session-bindings/muse";
const MUSE_HOOK_WORK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

#[derive(serde::Serialize, serde::Deserialize)]
struct MuseLaunch {
    #[serde(default)]
    launch_id: Uuid,
    #[serde(default)]
    session_root: PathBuf,
    #[serde(default)]
    context: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct MuseBinding {
    #[serde(default)]
    launch_id: Uuid,
    #[serde(default)]
    metadata: muxel_core::muse::MuseMetadata,
}

fn muse_pane_dir(data_dir: &Path, instance_id: Uuid) -> PathBuf {
    data_dir
        .join(MUSE_BINDING_DIR)
        .join(instance_id.to_string())
}

fn write_muse_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let parent = path.parent().context("Muse binding has no parent")?;
    std::fs::create_dir_all(parent)?;
    replace_muse_json(path, value)
}

fn replace_muse_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let temp = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    std::fs::write(&temp, serde_json::to_vec(value)?)?;
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    if let Err(error) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}

fn muse_env(name: &str, env: &[(String, String)]) -> Option<OsString> {
    env.iter()
        .rev()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| OsString::from(value))
        .or_else(|| std::env::var_os(name))
        .filter(|value| !value.is_empty())
}

fn muse_home(env: &[(String, String)]) -> Option<PathBuf> {
    muse_env("HOME", env)
        .or_else(|| muse_env("USERPROFILE", env))
        .map(PathBuf::from)
}

pub(crate) fn muse_data_dir(env: &[(String, String)]) -> Option<PathBuf> {
    muse_env("XDG_DATA_HOME", env)
        .map(PathBuf::from)
        .or_else(|| muse_home(env).map(|home| home.join(".local/share")))
        .map(|root| root.join("muse"))
}

/// Read directory names and stat one exact UUID candidate per date. Never open
/// session.jsonl or pick a sibling conversation by cwd, title or timestamp.
pub(crate) fn muse_session_exists(root: &Path, session_id: &str) -> std::io::Result<bool> {
    if Uuid::parse_str(session_id).is_err() {
        return Ok(false);
    }
    fn date_dirs(root: &Path, digits: usize) -> std::io::Result<Vec<PathBuf>> {
        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut dirs = Vec::new();
        for entry in entries {
            let entry = entry?;
            if entry.file_name().to_str().is_some_and(|name| {
                name.len() == digits && name.bytes().all(|b| b.is_ascii_digit())
            }) && entry.file_type()?.is_dir()
            {
                dirs.push(entry.path());
            }
        }
        Ok(dirs)
    }
    let store = root.join("sessions");
    for year in date_dirs(&store, 4)? {
        for month in date_dirs(&year, 2)? {
            for day in date_dirs(&month, 2)? {
                let candidate = day.join(session_id).join("session.jsonl");
                let exists = match std::fs::metadata(&candidate) {
                    Ok(metadata) => metadata.is_file(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                    Err(error) => return Err(error),
                };
                if exists
                    && let Ok(relative) = candidate.strip_prefix(&store)
                    && muxel_core::muse::session_log(session_id, &[relative.to_path_buf()])
                        .is_some()
                {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Whether omp saved conversation `session_id` in its sessions folder `root`:
/// a `<time>_<id>.jsonl` file in one of its per-cwd folders (or in `root`
/// itself). Reads names only. A missing `root` holds nothing. An id that
/// isn't a UUID is never one muxel passed to `--session-id`, so it can't be
/// judged.
pub(crate) fn omp_session_exists(root: &Path, session_id: &str) -> std::io::Result<bool> {
    if Uuid::parse_str(session_id).is_err() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not an omp session id",
        ));
    }
    let names = |dir: &Path| -> std::io::Result<Vec<(String, bool)>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            if let Some(name) = entry.file_name().to_str() {
                names.push((name.to_string(), entry.file_type()?.is_dir()));
            }
        }
        Ok(names)
    };
    let top = match names(root) {
        Ok(names) => names,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for (name, is_dir) in top {
        let found = if is_dir {
            names(&root.join(&name))?
                .iter()
                .any(|(file, _)| muxel_core::omp::is_session_file(file, session_id))
        } else {
            muxel_core::omp::is_session_file(&name, session_id)
        };
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A separate managed source leaves native user/project hook loading intact.
/// Existing managed handlers are copied verbatim before adding our handlers.
/// `None` when `args` choose the hooks themselves.
pub(crate) fn prepare_muse_hooks(
    data_dir: &Path,
    instance_id: Uuid,
    env: &[(String, String)],
    args: &[String],
    context: Option<&str>,
    reattaching: bool,
) -> Result<Option<String>> {
    let prepared = prepare_muse_hooks_inner(data_dir, instance_id, env, args, context, reattaching);
    if !reattaching && !matches!(&prepared, Ok(Some(_))) {
        // A plain replacement process cannot produce the previous launch's
        // hooks. Do not let its old metadata masquerade as a current binding.
        invalidate_muse_launch(data_dir, instance_id);
    }
    prepared
}

/// Whether [`prepare_muse_hooks`] can add the hooks to a new launch, without
/// writing anything.
pub(crate) fn muse_hooks_check(
    data_dir: &Path,
    env: &[(String, String)],
    args: &[String],
) -> Result<()> {
    if muxel_core::muse::has_hook_override(args) {
        bail!("the preset's Extra args replace Muse's hooks");
    }
    muse_hook_document(data_dir, Uuid::nil(), Uuid::nil(), env)?;
    muse_data_dir(env).context("could not resolve Muse session root")?;
    Ok(())
}

fn prepare_muse_hooks_inner(
    data_dir: &Path,
    instance_id: Uuid,
    env: &[(String, String)],
    args: &[String],
    context: Option<&str>,
    reattaching: bool,
) -> Result<Option<String>> {
    let pane_dir = muse_pane_dir(data_dir, instance_id);
    let hooks_path = pane_dir.join("hooks.json");
    let previous_nonce = reattaching
        .then(|| {
            serde_json::from_slice::<MuseLaunch>(&std::fs::read(pane_dir.join("launch.json")).ok()?)
                .ok()
                .map(|launch| launch.launch_id)
        })
        .flatten();
    match muxel_core::muse::hook_launch(reattaching, previous_nonce) {
        muxel_core::muse::HookLaunch::Reattach(_) => {
            if !hooks_path.is_file() {
                bail!(
                    "surviving Muse tmux process has no managed hook file; leaving its launch unchanged"
                );
            }
            // tmux -A ignores this command when attaching. Preserve the exact
            // launch, context, managed file and nonce already held by Muse.
            return Ok(Some(muse_hook_argument(&hooks_path)?));
        }
        muxel_core::muse::HookLaunch::Unmanaged => {
            bail!(
                "surviving Muse tmux process has no known hook launch; cannot install hooks by reattaching"
            );
        }
        muxel_core::muse::HookLaunch::Start => {}
    }
    // A custom invocation may replace the same source. Preserve its meaning
    // rather than silently winning a duplicate -c override.
    if muxel_core::muse::has_hook_override(args) {
        return Ok(None);
    }
    let nonce = Uuid::new_v4();
    let document = muse_hook_document(data_dir, instance_id, nonce, env)?;
    let launch = MuseLaunch {
        launch_id: nonce,
        session_root: muse_data_dir(env).context("could not resolve Muse session root")?,
        context: context.map(str::to_string),
    };
    write_muse_json(&pane_dir.join("launch.json"), &launch)?;
    write_muse_json(&hooks_path, &document)?;
    cleanup_muse_launch_files(&pane_dir, Some(nonce))?;
    Ok(Some(muse_hook_argument(&hooks_path)?))
}

/// The user's managed Muse hooks with muxel's added. Reads only.
fn muse_hook_document(
    data_dir: &Path,
    instance_id: Uuid,
    nonce: Uuid,
    env: &[(String, String)],
) -> Result<Value> {
    let config = muse_env("XDG_CONFIG_HOME", env)
        .map(PathBuf::from)
        .or_else(|| muse_home(env).map(|home| home.join(".config")))
        .context("could not resolve Muse configuration root")?;
    let settings_path = config.join("muse/settings.json");
    let settings: Value = match std::fs::read(&settings_path) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("parsing Muse settings")?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(error).context("reading Muse settings"),
    };
    let prior = match settings
        .get("managed_hooks_path")
        .filter(|value| !value.is_null())
    {
        Some(value) => {
            let path = PathBuf::from(
                value
                    .as_str()
                    .context("managed_hooks_path must be a string")?,
            );
            let path = if path.is_absolute() {
                path
            } else {
                settings_path.parent().unwrap().join(path)
            };
            serde_json::from_slice(
                &std::fs::read(path).context("reading existing managed Muse hooks")?,
            )
            .context("parsing existing managed Muse hooks")?
        }
        None => json!({}),
    };
    let executable = std::env::current_exe()?;
    let exe = executable
        .to_str()
        .context("Muse hook executable path is not UTF-8")?;
    let data = data_dir
        .to_str()
        .context("Muse hook data path is not UTF-8")?;
    let command = muxel_core::muse::hook_command(exe, data, instance_id, nonce, cfg!(windows));
    muxel_core::muse::merge_hook_document(prior, &command)
        .map_err(|error| anyhow::anyhow!(match error {
            muxel_core::muse::HookDocumentError::StrictSchema =>
                "existing managed Muse hooks use the strict name/timeout_ms schema, which can't hold muxel's",
            muxel_core::muse::HookDocumentError::Malformed =>
                "existing managed Muse hook document is malformed",
        }))
}

fn muse_hook_argument(path: &Path) -> Result<String> {
    Ok(format!(
        "managed_hooks_path={}",
        serde_json::to_string(path)?
    ))
}

fn cleanup_muse_launch_files(pane_dir: &Path, current: Option<Uuid>) -> Result<()> {
    for entry in std::fs::read_dir(pane_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        let stale_nonce = path.extension().is_some_and(|ext| ext == "json")
            && path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(|stem| Uuid::parse_str(stem).ok())
                .is_some_and(|nonce| Some(nonce) != current);
        if stale_nonce || path.extension().is_some_and(|ext| ext == "tmp") {
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn invalidate_muse_launch(data_dir: &Path, instance_id: Uuid) {
    let pane = muse_pane_dir(data_dir, instance_id);
    // A user may explicitly reuse the generated hooks file as a managed source.
    // Declining that source must keep it intact; only launch metadata is ours
    // to invalidate here. Permanent pane closure removes the whole directory.
    let result = (|| -> Result<()> {
        match std::fs::remove_file(pane.join("launch.json")) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        cleanup_muse_launch_files(&pane, None)
    })();
    if let Err(error) = result {
        log::warn!(
            "could not invalidate Muse pane launch {}: {error:#}",
            pane.display()
        );
    }
}

/// Remove only the permanently closed pane's provider directory.
pub(crate) fn clear_muse_binding(data_dir: &Path, instance_id: Uuid) {
    let path = muse_pane_dir(data_dir, instance_id);
    if let Err(error) = std::fs::remove_dir_all(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!(
            "could not remove closed Muse pane bindings {}: {error}",
            path.display()
        );
    }
}

/// Early CLI route; never initializes GPUI, even for malformed hook arguments.
/// The caller must exit immediately when this returns true. All hook I/O,
/// including stdin/stdout and filesystem access, runs in the bounded worker.
/// A stalled worker is abandoned by process::exit, never joined during shutdown.
pub(crate) fn run_muse_hook_from_args(args: &[OsString]) -> bool {
    if args.first().is_none_or(|arg| arg != MUSE_HOOK_FLAG) {
        return false;
    }
    // Only Unicode arguments can name the pane, data directory and launch.
    let args: Option<Vec<String>> = args
        .iter()
        .map(|arg| arg.to_str().map(str::to_string))
        .collect();
    wait_for_muse_hook(MUSE_HOOK_WORK_TIMEOUT, move || {
        // These observation/context hooks must not turn provider I/O errors
        // into a failed hook or add unbounded stderr writes to the exit path.
        if let Some(args) = args {
            let _ = run_muse_hook(&args);
        }
    });
    true
}

fn wait_for_muse_hook(
    timeout: std::time::Duration,
    action: impl FnOnce() + Send + 'static,
) -> bool {
    let (finished, completion) = std::sync::mpsc::channel();
    if std::thread::Builder::new()
        .name("muse-hook".into())
        .spawn(move || {
            action();
            let _ = finished.send(());
        })
        .is_err()
    {
        return false;
    }
    completion.recv_timeout(timeout).is_ok()
}

fn run_muse_hook(args: &[String]) -> Result<()> {
    if args.len() != 4 {
        bail!("{MUSE_HOOK_FLAG} requires pane UUID, data directory and launch UUID");
    }
    let instance = Uuid::parse_str(&args[1])?;
    let data = Path::new(&args[2]);
    if !data.is_absolute() {
        bail!("Muse hook data directory must be absolute");
    }
    let nonce = Uuid::parse_str(&args[3])?;
    let Some(root) = std::env::var_os("MUSE_SESSION_ID").and_then(|s| s.into_string().ok()) else {
        return Ok(());
    };
    if let Some(context) =
        write_muse_binding_from_reader(data, instance, nonce, &root, std::io::stdin().lock())?
    {
        println!(
            "{}",
            json!({"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":context}})
        );
    }
    Ok(())
}

pub(crate) fn write_muse_binding_from_reader(
    data: &Path,
    instance: Uuid,
    nonce: Uuid,
    root: &str,
    reader: impl std::io::Read,
) -> Result<Option<String>> {
    let pane = muse_pane_dir(data, instance);
    let launch: MuseLaunch = serde_json::from_slice(&std::fs::read(pane.join("launch.json"))?)?;
    if launch.launch_id != nonce {
        return Ok(None);
    }
    let event: muxel_core::muse::MuseEvent = serde_json::from_reader(reader.take(1024 * 1024))?;
    let Some(metadata) = muxel_core::muse::metadata(event, root) else {
        return Ok(None);
    };
    if !metadata.cwd.is_absolute() {
        bail!("Muse hook cwd must be absolute");
    }
    let start = metadata.state == muxel_core::muse::MuseState::Idle;
    // A late old process writes only its own launch file, never the replacement's.
    // Only allowlisted metadata is serialized, never raw hook input.
    // A pane can close while the helper reads stdin. Do not recreate its
    // removed directory when that late handler finishes.
    replace_muse_json(
        &pane.join(format!("{nonce}.json")),
        &MuseBinding {
            launch_id: nonce,
            metadata,
        },
    )?;
    Ok(if start { launch.context } else { None })
}

/// The current launch's latest hook metadata and when it was recorded. A new
/// conversation must exist in the launch's session store.
pub(crate) fn read_muse_binding(
    data_dir: &Path,
    instance_id: Uuid,
    current: Option<&str>,
) -> Option<(muxel_core::muse::MuseMetadata, Option<SystemTime>)> {
    let pane = muse_pane_dir(data_dir, instance_id);
    let launch: MuseLaunch =
        serde_json::from_slice(&std::fs::read(pane.join("launch.json")).ok()?).ok()?;
    let mut record = std::fs::File::open(pane.join(format!("{}.json", launch.launch_id))).ok()?;
    let modified = record.metadata().and_then(|meta| meta.modified()).ok();
    let mut bytes = Vec::new();
    record.read_to_end(&mut bytes).ok()?;
    let binding: MuseBinding = serde_json::from_slice(&bytes).ok()?;
    (launch.launch_id == binding.launch_id
        && !launch.launch_id.is_nil()
        && Uuid::parse_str(&binding.metadata.session_id).is_ok()
        && (current == Some(binding.metadata.session_id.as_str())
            || muse_session_exists(&launch.session_root, &binding.metadata.session_id).ok()?))
    .then_some((binding.metadata, modified))
}

#[cfg(test)]
mod omp_tests {
    use super::omp_session_exists;
    use uuid::Uuid;

    #[test]
    fn omp_store_finds_a_conversation_by_its_exact_id_in_any_cwd_folder() {
        let root = std::env::temp_dir().join(format!("muxel-omp-test-{}", Uuid::new_v4()));
        let saved = Uuid::new_v4().to_string();
        let never = Uuid::new_v4().to_string();
        assert!(
            !omp_session_exists(&root, &saved).unwrap(),
            "no store yet means nothing saved"
        );
        let project = root.join("-Projects-repo");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(root.join("-Projects-other")).unwrap();
        std::fs::write(
            project.join(format!("2026-12-14T18-59-03-008Z_{saved}.jsonl")),
            "only the name matters",
        )
        .unwrap();
        // A neighbour whose id merely ends the same is a different conversation.
        std::fs::write(
            project.join(format!("2026-12-14T18-59-03-008Z_x{never}.jsonl")),
            "",
        )
        .unwrap();
        assert!(omp_session_exists(&root, &saved).unwrap());
        assert!(!omp_session_exists(&root, &never).unwrap());
        assert!(omp_session_exists(&root, "../-Projects-repo").is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod muse_tests {
    use super::{
        MuseBinding, MuseLaunch, clear_muse_binding, muse_hooks_check, muse_pane_dir,
        muse_session_exists, prepare_muse_hooks_inner, read_muse_binding, wait_for_muse_hook,
        write_muse_binding_from_reader, write_muse_json,
    };
    use muxel_core::muse::MuseState;
    use serde_json::json;
    use std::io::Cursor;
    use uuid::Uuid;

    /// Tests here ask only whether the hooks were added.
    fn prepare_muse_hooks(
        data_dir: &std::path::Path,
        pane: Uuid,
        env: &[(String, String)],
        args: &[String],
        context: Option<&str>,
        reattaching: bool,
    ) -> Option<String> {
        super::prepare_muse_hooks(data_dir, pane, env, args, context, reattaching)
            .ok()
            .flatten()
    }

    #[test]
    fn muse_hooks_are_checked_without_writing_anything() {
        let (root, _, env) = hook_fixture();
        let settings = root.join("config/muse/settings.json");
        let check = |args: &[String]| muse_hooks_check(&root, &env, args);
        check(&[]).unwrap();
        let error = check(&["-c".into(), "hooks={}".into()]).unwrap_err();
        assert!(error.to_string().contains("Extra args"), "{error}");
        std::fs::write(&settings, "not JSON").unwrap();
        let error = check(&[]).unwrap_err();
        assert!(error.to_string().contains("Muse settings"), "{error}");
        std::fs::write(&settings, r#"{"managed_hooks_path":"managed.json"}"#).unwrap();
        let strict = json!({"hooks":{"Stop":[{"hooks":[{"name":"policy"}]}]}});
        std::fs::write(root.join("config/muse/managed.json"), strict.to_string()).unwrap();
        let error = check(&[]).unwrap_err();
        assert!(error.to_string().contains("strict"), "{error}");
        assert!(!root.join(super::MUSE_BINDING_DIR).exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    fn hook_fixture() -> (std::path::PathBuf, Uuid, Vec<(String, String)>) {
        let root = std::env::temp_dir().join(format!("muxel-muse-lifecycle-{}", Uuid::new_v4()));
        std::fs::create_dir_all(root.join("config/muse")).unwrap();
        let env = vec![
            (
                "XDG_CONFIG_HOME".into(),
                root.join("config").to_string_lossy().into_owned(),
            ),
            (
                "XDG_DATA_HOME".into(),
                root.join("data").to_string_lossy().into_owned(),
            ),
        ];
        (root, Uuid::new_v4(), env)
    }

    #[test]
    fn muse_strict_managed_schema_launches_plainly_without_changing_sources() {
        for marker in [json!({"name":"policy"}), json!({"timeout_ms":5000})] {
            let (root, pane, env) = hook_fixture();
            let settings_path = root.join("config/muse/settings.json");
            let managed_path = root.join("config/muse/managed.json");
            let settings =
                json!({"managed_hooks_path":"managed.json", "hooks":{"Stop":[]}}).to_string();
            std::fs::write(&settings_path, &settings).unwrap();
            std::fs::write(&managed_path, "{}").unwrap();
            assert!(prepare_muse_hooks(&root, pane, &env, &[], None, false).is_some());
            let mut handler = json!({"type":"command", "command":"policy-hook"});
            handler
                .as_object_mut()
                .unwrap()
                .extend(marker.as_object().unwrap().clone());
            let strict = json!({"hooks":{"SessionStart":[{"hooks":[handler]}]}}).to_string();
            std::fs::write(&managed_path, &strict).unwrap();
            let error = prepare_muse_hooks_inner(&root, pane, &env, &[], None, false).unwrap_err();
            assert!(error.to_string().contains("strict name/timeout_ms schema"));
            assert!(prepare_muse_hooks(&root, pane, &env, &[], None, false).is_none());
            assert_eq!(std::fs::read_to_string(&settings_path).unwrap(), settings);
            assert_eq!(std::fs::read_to_string(&managed_path).unwrap(), strict);
            assert!(
                !muse_pane_dir(&root, pane).join("launch.json").exists(),
                "plain launch retained a stale binding"
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn muse_strict_hook_source_in_its_provider_directory_is_preserved_when_declined() {
        let (root, pane, env) = hook_fixture();
        prepare_muse_hooks(&root, pane, &env, &[], None, false).unwrap();
        let dir = muse_pane_dir(&root, pane);
        let source = dir.join("hooks.json");
        let strict = json!({"hooks":{"SessionStart":[{"hooks":[{"name":"policy", "timeout_ms":5000, "command":"policy-hook"}]}]}}).to_string();
        std::fs::write(&source, &strict).unwrap();
        let settings = json!({"managed_hooks_path":source}).to_string();
        std::fs::write(root.join("config/muse/settings.json"), &settings).unwrap();
        assert!(prepare_muse_hooks(&root, pane, &env, &[], None, false).is_none());
        assert_eq!(std::fs::read_to_string(&source).unwrap(), strict);
        assert!(!dir.join("launch.json").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn muse_tmux_reattach_keeps_nonce_context_and_accepts_surviving_hooks() {
        let (root, pane, env) = hook_fixture();
        let argument =
            prepare_muse_hooks(&root, pane, &env, &[], Some("original context"), false).unwrap();
        let dir = muse_pane_dir(&root, pane);
        let launch_bytes = std::fs::read(dir.join("launch.json")).unwrap();
        let hooks_bytes = std::fs::read(dir.join("hooks.json")).unwrap();
        let launch: MuseLaunch = serde_json::from_slice(&launch_bytes).unwrap();
        // A reattach must not reinterpret settings changed since Muse started.
        std::fs::write(root.join("config/muse/settings.json"), "not JSON").unwrap();
        assert_eq!(
            prepare_muse_hooks(&root, pane, &env, &[], Some("replacement context"), true),
            Some(argument)
        );
        assert_eq!(
            std::fs::read(dir.join("launch.json")).unwrap(),
            launch_bytes
        );
        assert_eq!(std::fs::read(dir.join("hooks.json")).unwrap(), hooks_bytes);
        let session = Uuid::new_v4().to_string();
        let event = json!({"session_id":session, "cwd":root, "hook_event_name":"Notification", "notification_type":"permission_prompt"});
        write_muse_binding_from_reader(
            &root,
            pane,
            launch.launch_id,
            &session,
            Cursor::new(event.to_string()),
        )
        .unwrap();
        assert_eq!(
            read_muse_binding(&root, pane, Some(&session))
                .unwrap()
                .0
                .state,
            MuseState::Blocked
        );
        let unknown = Uuid::new_v4();
        assert!(prepare_muse_hooks(&root, unknown, &env, &[], None, true).is_none());
        assert!(!muse_pane_dir(&root, unknown).exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn muse_new_process_rotates_nonce_and_cleans_only_its_owned_records() {
        let (root, pane, env) = hook_fixture();
        prepare_muse_hooks(&root, pane, &env, &[], None, false).unwrap();
        let dir = muse_pane_dir(&root, pane);
        let old: MuseLaunch =
            serde_json::from_slice(&std::fs::read(dir.join("launch.json")).unwrap()).unwrap();
        let old_record = dir.join(format!("{}.json", old.launch_id));
        std::fs::write(&old_record, "{}").unwrap();
        std::fs::write(dir.join("interrupted.tmp"), "{}").unwrap();
        let sibling = Uuid::new_v4();
        prepare_muse_hooks(&root, sibling, &env, &[], None, false).unwrap();
        let sibling_hooks = muse_pane_dir(&root, sibling).join("hooks.json");
        let sibling_bytes = std::fs::read(&sibling_hooks).unwrap();
        prepare_muse_hooks(&root, pane, &env, &[], None, false).unwrap();
        let new: MuseLaunch =
            serde_json::from_slice(&std::fs::read(dir.join("launch.json")).unwrap()).unwrap();
        assert_ne!(old.launch_id, new.launch_id);
        assert!(!old_record.exists());
        assert!(!dir.join("interrupted.tmp").exists());
        assert!(dir.join("hooks.json").is_file());
        assert_eq!(std::fs::read(&sibling_hooks).unwrap(), sibling_bytes);
        clear_muse_binding(&root, pane);
        assert!(!dir.exists());
        assert_eq!(std::fs::read(&sibling_hooks).unwrap(), sibling_bytes);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn muse_late_hook_cannot_recreate_a_permanently_closed_pane_directory() {
        struct CloseOnRead {
            pane: Option<std::path::PathBuf>,
            input: Cursor<String>,
        }
        impl std::io::Read for CloseOnRead {
            fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
                if let Some(pane) = self.pane.take() {
                    std::fs::remove_dir_all(pane)?;
                }
                std::io::Read::read(&mut self.input, bytes)
            }
        }
        let (root, pane, env) = hook_fixture();
        prepare_muse_hooks(&root, pane, &env, &[], None, false).unwrap();
        let dir = muse_pane_dir(&root, pane);
        let launch: MuseLaunch =
            serde_json::from_slice(&std::fs::read(dir.join("launch.json")).unwrap()).unwrap();
        let session = Uuid::new_v4().to_string();
        let event = json!({"session_id":session, "cwd":root, "hook_event_name":"Stop"});
        let reader = CloseOnRead {
            pane: Some(dir.clone()),
            input: Cursor::new(event.to_string()),
        };
        assert!(
            write_muse_binding_from_reader(&root, pane, launch.launch_id, &session, reader)
                .is_err()
        );
        assert!(!dir.exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn muse_hook_deadline_returns_before_a_blocked_worker_finishes() {
        let (release, blocked) = std::sync::mpsc::channel();
        let (finished, completion) = std::sync::mpsc::channel();
        assert!(!wait_for_muse_hook(
            std::time::Duration::from_millis(20),
            move || {
                blocked.recv().unwrap();
                finished.send(()).unwrap();
            }
        ));
        assert!(completion.try_recv().is_err());
        release.send(()).unwrap();
        completion
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
    }

    #[test]
    fn muse_fixture_store_binds_two_panes_and_ignores_transcript_contents() {
        let root = std::env::temp_dir().join(format!("muxel-muse-test-{}", Uuid::new_v4()));
        let cwd = root.join("same-folder");
        std::fs::create_dir_all(&cwd).unwrap();
        for _ in 0..2 {
            let pane = Uuid::new_v4();
            let session = Uuid::new_v4().to_string();
            let nonce = Uuid::new_v4();
            let pane_dir = muse_pane_dir(&root, pane);
            let store = root.join("muse");
            write_muse_json(
                &pane_dir.join("launch.json"),
                &MuseLaunch {
                    launch_id: nonce,
                    session_root: store.clone(),
                    context: Some("launch context".into()),
                },
            )
            .unwrap();
            let transcript = store
                .join("sessions/2026/10/15")
                .join(&session)
                .join("session.jsonl");
            std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
            std::fs::write(
                &transcript,
                "deliberately not JSON; only the filename matters",
            )
            .unwrap();
            let event = json!({"hook_event_name":"SessionStart","session_id":session,"cwd":cwd,"prompt":"do not retain this content"});
            let context = write_muse_binding_from_reader(
                &root,
                pane,
                nonce,
                &session,
                Cursor::new(event.to_string()),
            )
            .unwrap();
            assert_eq!(context.as_deref(), Some("launch context"));
            let (binding, recorded) = read_muse_binding(&root, pane, None).unwrap();
            assert!(recorded.is_some());
            assert_eq!(binding.session_id, session);
            assert_eq!(binding.state, MuseState::Idle);
            let stored = std::fs::read_to_string(pane_dir.join(format!("{nonce}.json"))).unwrap();
            assert!(!stored.contains("do not retain"));
            assert!(!stored.contains("prompt"));
            assert!(muse_session_exists(&store, &session).unwrap());
            std::fs::remove_file(transcript).unwrap();
            assert!(read_muse_binding(&root, pane, None).is_none());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn muse_replaced_launch_rejects_delayed_old_hook_and_binding() {
        let root = std::env::temp_dir().join(format!("muxel-muse-stale-{}", Uuid::new_v4()));
        let pane = Uuid::new_v4();
        let old = Uuid::new_v4();
        let new = Uuid::new_v4();
        let dir = muse_pane_dir(&root, pane);
        write_muse_json(
            &dir.join("launch.json"),
            &MuseLaunch {
                launch_id: new,
                session_root: root.join("muse"),
                context: None,
            },
        )
        .unwrap();
        assert!(
            write_muse_binding_from_reader(
                &root,
                pane,
                old,
                "invalid",
                Cursor::new("must not even parse this")
            )
            .unwrap()
            .is_none()
        );
        write_muse_json(
            &dir.join(format!("{old}.json")),
            &MuseBinding {
                launch_id: old,
                metadata: Default::default(),
            },
        )
        .unwrap();
        assert!(read_muse_binding(&root, pane, None).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn muse_per_run_file_preserves_user_and_managed_hooks_without_global_writes() {
        let root = std::env::temp_dir().join(format!("muxel-muse-hooks-{}", Uuid::new_v4()));
        let config = root.join("config");
        std::fs::create_dir_all(config.join("muse")).unwrap();
        let managed = config.join("muse/managed.json");
        let prior =
            json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":"existing-managed"}]}]}});
        std::fs::write(&managed, prior.to_string()).unwrap();
        let settings=json!({"managed_hooks_path":"managed.json","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"existing-user"}]}]}}).to_string();
        let settings_path = config.join("muse/settings.json");
        std::fs::write(&settings_path, &settings).unwrap();
        let pane = Uuid::new_v4();
        let env = vec![
            (
                "XDG_CONFIG_HOME".into(),
                config.to_string_lossy().into_owned(),
            ),
            (
                "XDG_DATA_HOME".into(),
                root.join("data").to_string_lossy().into_owned(),
            ),
        ];
        let argument = prepare_muse_hooks(&root, pane, &env, &[], Some("context"), false).unwrap();
        assert!(argument.starts_with("managed_hooks_path="));
        let generated: serde_json::Value = serde_json::from_slice(
            &std::fs::read(muse_pane_dir(&root, pane).join("hooks.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(generated["hooks"]["Stop"][0], prior["hooks"]["Stop"][0]);
        assert_eq!(std::fs::read_to_string(settings_path).unwrap(), settings);
        assert_eq!(std::fs::read_to_string(managed).unwrap(), prior.to_string());
        assert!(
            prepare_muse_hooks(
                &root,
                pane,
                &env,
                &["-c".into(), "hooks={}".into()],
                None,
                false
            )
            .is_none()
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}

const CLAUDE_BINDING_DIR: &str = "provider-session-bindings/claude";
const CLAUDE_SETTINGS_DIR: &str = "provider-session-bindings/claude/settings";
const CLAUDE_HOOK_FLAG: &str = "--claude-session-hook";
const MAX_HOOK_INPUT_BYTES: u64 = 64 * 1024;
/// The field the hook adds to Claude's event: see [`ClaudeHookStamp`].
pub(crate) const HOOK_STAMP_FIELD: &str = "muxel_hook";
pub(crate) const MUXEL_INSTANCE_ID_ENV: &str = muxel_core::control::INSTANCE_ID_ENV;

/// The process muxel starts for a pane, for [`pane_env`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneProcess {
    /// The pane's program itself, on this computer.
    Program,
    /// A tmux client; the program runs in a tmux session on this computer.
    TmuxClient,
    /// An ssh client; the program runs on another computer.
    SshClient,
}

/// Add the proof to a direct PTY launch. Local tmux issues its proof from
/// inside the new session's agent wrapper.
pub(crate) fn prepare_task_launch(
    spec: &mut muxel_terminal::CommandSpec,
    linked: bool,
    process: PaneProcess,
) -> anyhow::Result<Option<muxel_core::control::TaskLaunchHash>> {
    if !linked || process != PaneProcess::Program {
        return Ok(None);
    }
    let (token, hash) = crate::task_launch::new_proof()?;
    spec.task_launch_token = Some(token);
    Ok(Some(hash))
}

/// The environment a pane's process starts with, on top of muxel's own: the
/// variables to set (what the preset and instance set, then `launch`, what the
/// launch itself needs, such as ssh's password), and the ones to remove.
///
/// The pane's own program also gets `MUXEL_INSTANCE_ID`, the id of the pane it
/// runs in, which `muxel ctl` takes as AGENT and Claude's session hook reads to
/// say which pane switched conversations. It replaces any value set for it,
/// since only muxel knows which pane that is.
///
/// A tmux or ssh client has none at all, not even one muxel itself inherited
/// (from a pane it was started in) or one set for it, since each can pass its
/// environment on to the program. A tmux pane's program starts from the tmux
/// server's environment and gets its id through [`tmux_pane_args`], but tmux
/// copies the variables its `update-environment` option names from the client
/// into a new session, so a user who names this one would hand the session the
/// client's. An ssh `SendEnv` naming this variable could forward the client's
/// local control id to the remote program, where it does not identify that
/// program.
///
/// Under an isolated root, configured profile variables are never trusted,
/// including case variants on Windows. Direct programs and ssh clients inherit
/// the exact startup root (which need not be Unicode) and have no control
/// override. Only the tmux launch supplies its constructed matching endpoint.
pub(crate) fn pane_env(
    configured: &[(String, String)],
    launch: Vec<(String, String)>,
    instance_id: Uuid,
    process: PaneProcess,
    isolated: bool,
) -> (Vec<(String, String)>, Vec<String>) {
    let profile_key = |key: &str| {
        key.eq_ignore_ascii_case(muxel_store::USER_DATA_DIR_ENV)
            || key.eq_ignore_ascii_case(crate::control::CONTROL_ENV)
    };
    let mut env: Vec<_> = configured
        .iter()
        .filter(|(key, _)| !isolated || !profile_key(key))
        .cloned()
        .collect();
    env.extend(launch);
    let mut removed = Vec::new();
    if isolated && process != PaneProcess::TmuxClient {
        env.retain(|(key, _)| !profile_key(key));
        removed.push(crate::control::CONTROL_ENV.to_string());
    }
    let not_the_id = |(key, _): &(String, String)| !key.eq_ignore_ascii_case(MUXEL_INSTANCE_ID_ENV);
    match process {
        PaneProcess::Program => {
            env.retain(not_the_id);
            env.push((MUXEL_INSTANCE_ID_ENV.to_string(), instance_id.to_string()));
            (env, removed)
        }
        PaneProcess::TmuxClient | PaneProcess::SshClient => {
            env.retain(not_the_id);
            removed.push(MUXEL_INSTANCE_ID_ENV.to_string());
            (env, removed)
        }
    }
}

/// The tmux arguments for a local pane kept in tmux session `session` on the
/// server `socket` (see `integrations::local_tmux_socket`), running `program`
/// (with none, the user's shell).
///
/// The program starts from the tmux server's environment, not this client's, so
/// the pane's id and isolated profile are handed over with `new-session -e`
/// (`session_env`: tmux 3.2 and later). Older tmux cannot launch isolated panes.
/// No preset environment or secrets go into argv. First, on every tmux, the id
/// is cleared from the server: one started
/// from inside another pane (by a `tmux` typed in a shell pane, or by a muxel run
/// there) has that pane's id, which a program started without `-e` would take as
/// its own. So is the folder of a Claude background session: with that, muxel's hook
/// reports nothing.
pub(crate) struct LocalTmuxLaunch {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

pub(crate) fn tmux_pane_args(
    socket: muxel_core::tmux::Socket,
    session: &str,
    program: Option<(&str, &[String])>,
    instance_id: Uuid,
    session_env: bool,
    user_data_root: Option<&Path>,
    task: Option<(&str, &str)>,
) -> Result<LocalTmuxLaunch, muxel_core::isolated_root::TmuxEnvironmentError> {
    let env = muxel_core::isolated_root::local_tmux_environment(
        user_data_root,
        instance_id,
        session_env,
    )?;
    // No `-c`: the client is spawned with `cwd` already, which is what tmux uses
    // for a new session anyway. Passing it would put the project's path in this
    // client's argv for no gain.
    let socket = user_data_root
        .filter(|root| !root.as_os_str().is_empty())
        .map(muxel_core::tmux::Socket::isolated)
        .unwrap_or(socket);
    let command = match task {
        Some((helper, id)) => Some(muxel_core::tmux::task_pane_program(helper, id, program)),
        None => {
            program.map(|(program, args)| muxel_core::tmux::control_pane_program(program, args))
        }
    };
    let args = socket.argv(muxel_core::tmux::launch_session_args_with_command(
        session,
        None,
        command.as_deref(),
        &env,
        &[
            MUXEL_INSTANCE_ID_ENV,
            muxel_core::control::TASK_LAUNCH_TOKEN_ENV,
            muxel_core::child_env::CLAUDE_JOB_DIR_ENV,
        ],
    ));
    // The same profile values on the client cover user-defined
    // update-environment options during attach. pane_env strips the pane id.
    Ok(LocalTmuxLaunch { args, env })
}

/// [`tmux_pane_args`] for a pane that only attaches to `session` and starts
/// nothing (see `Instance::attaches_only`): a session that has ended is not
/// created again, so no program, argument or variable of the pane is run here.
pub(crate) fn tmux_attach_args(
    socket: muxel_core::tmux::Socket,
    session: &str,
    instance_id: Uuid,
    session_env: bool,
    user_data_root: Option<&Path>,
) -> Result<LocalTmuxLaunch, muxel_core::isolated_root::TmuxEnvironmentError> {
    let env = muxel_core::isolated_root::local_tmux_environment(
        user_data_root,
        instance_id,
        session_env,
    )?;
    let socket = user_data_root
        .filter(|root| !root.as_os_str().is_empty())
        .map(muxel_core::tmux::Socket::isolated)
        .unwrap_or(socket);
    let args = socket.argv(muxel_core::tmux::attach_session_args(
        session,
        &[
            MUXEL_INSTANCE_ID_ENV,
            muxel_core::control::TASK_LAUNCH_TOKEN_ENV,
            muxel_core::child_env::CLAUDE_JOB_DIR_ENV,
        ],
    ));
    Ok(LocalTmuxLaunch { args, env })
}

/// What the hook adds to the record it writes: a nonce naming this write, and
/// when it ran. A record with a nonce muxel hasn't seen means a SessionStart ran
/// since the last one, even when it names the conversation already bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClaudeHookStamp {
    pub nonce: Uuid,
    pub recorded_at: SystemTime,
}

/// A pane's binding record, validated, from one read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClaudeBinding {
    pub session_id: String,
    pub path: PathBuf,
    pub cwd: PathBuf,
    pub from_resume: bool,
    /// `None` for a record written by an older muxel's hook.
    pub stamp: Option<ClaudeHookStamp>,
}

/// Every unseen receipt starts a binding, even for the bound UUID, except a
/// proven startup receipt for this launch. Retrying the same receipt never does.
/// `current` and `seen` are receipt identities ([`ClaimedClaudeRecord::identity`]):
/// a record's exact bytes and preserved write time, so a stamped invocation and
/// an older hook's unstamped one are both told apart from an acknowledgement retry.
pub(crate) fn claude_record_switches(
    binding: &ClaudeBinding,
    current: &str,
    seen: Option<&str>,
    bound: Option<&str>,
    confirms_launch: bool,
) -> bool {
    seen != Some(current)
        && (bound != Some(binding.session_id.as_str()) || !(seen.is_none() && confirms_launch))
}

pub(crate) fn claude_receipt_confirms_launch(
    binding: &ClaudeBinding,
    receipt_at: Option<SystemTime>,
    launched_at: SystemTime,
    resumed: bool,
    first_submission_at: Option<SystemTime>,
) -> bool {
    resumed
        && binding.from_resume
        && receipt_at.is_some_and(|at| {
            at >= launched_at && first_submission_at.is_none_or(|submitted| at < submitted)
        })
}

pub(crate) fn hook_instance_from_args(
    args: impl IntoIterator<Item = OsString>,
    env_instance_id: Option<OsString>,
) -> std::result::Result<Option<Uuid>, String> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == CLAUDE_HOOK_FLAG {
            // Old settings files passed the UUID as argv. Keep accepting that form so
            // hooks from an already-running pane survive a Muxel upgrade. New settings
            // route the pane through inherited environment instead.
            let raw = args.next().or(env_instance_id).ok_or_else(|| {
                format!(
                    "{CLAUDE_HOOK_FLAG} requires an instance UUID argument or {MUXEL_INSTANCE_ID_ENV}"
                )
            })?;
            let raw = raw
                .to_str()
                .ok_or_else(|| format!("{CLAUDE_HOOK_FLAG} requires a UTF-8 instance UUID"))?;
            let id = Uuid::parse_str(raw)
                .map_err(|_| format!("{CLAUDE_HOOK_FLAG} requires a valid instance UUID"))?;
            return Ok(Some(id));
        }
    }
    Ok(None)
}

pub(crate) fn run_claude_session_hook(instance_id: Uuid) -> Result<()> {
    let data_dir = muxel_store::data_dir().context("could not determine muxel data directory")?;
    let mut input = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_HOOK_INPUT_BYTES + 1)
        .read_to_end(&mut input)
        .context("reading Claude SessionStart input")?;
    // Claude's daemon runs every background session in the environment of whichever
    // pane started the daemon, so the pane id here can be another pane's. A `/fork`
    // copy starts there too, while the person stays in the original. A pane whose
    // conversation Claude moved there learns it from the old transcript (see
    // [`claude_continued_in`]).
    if std::env::var_os(muxel_core::child_env::CLAUDE_JOB_DIR_ENV)
        .is_some_and(|dir| !dir.is_empty())
    {
        return Ok(());
    }
    write_claude_binding_from_reader(&data_dir, instance_id, input.as_slice())
}

/// The short id `claude attach` takes for the background session that has the
/// conversation `session`, while Claude lists it. It names the session's folder,
/// the conversation's id begins with it, and the state in the folder has the whole
/// id. The folder goes when someone deletes the session. One that has merely stopped
/// keeps it, and attaching starts that one again.
pub(crate) fn claude_background_session(home: &Path, session: &str) -> Option<String> {
    let id = session.get(..8)?;
    let state = home.join(".claude/jobs").join(id).join("state.json");
    let mut bytes = Vec::new();
    let file = std::fs::File::open(state).ok()?;
    file.take(16 << 20).read_to_end(&mut bytes).ok()?;
    let state: Value = serde_json::from_slice(&bytes).ok()?;
    (state.get("sessionId").and_then(Value::as_str) == Some(session)).then(|| id.to_owned())
}

/// Whether Claude can open the conversation `next` that it went on in. Right after the
/// move the new transcript has no message, only a title, say. `claude --resume` finds no
/// conversation in that, so until the first message only its background session has it.
pub(crate) fn claude_can_open(home: &Path, next: &ClaudeContinued) -> bool {
    next.path.is_file()
        && (claude_background_session(home, &next.session_id).is_some()
            || claude_has_message(&next.path))
}

fn claude_has_message(transcript: &Path) -> bool {
    use std::io::BufRead as _;
    const LOOK: u64 = 4 << 20;
    let Ok(file) = std::fs::File::open(transcript) else {
        return false;
    };
    // One this long isn't new.
    file.metadata().is_ok_and(|file| file.len() > LOOK)
        || std::io::BufReader::new(file)
            .split(b'\n')
            .map_while(Result::ok)
            .filter_map(|line| serde_json::from_slice::<Value>(&line).ok())
            .any(|line| matches!(line["type"].as_str(), Some("user" | "assistant")))
}

/// Where the transcript of a pane's conversation `session` is: at the `saved` path,
/// unless that is another conversation's.
pub(crate) fn claude_transcript(
    home: &Path,
    cwd: &Path,
    saved: Option<&Path>,
    session: &str,
) -> Option<PathBuf> {
    let id = Uuid::parse_str(session).ok()?;
    Some(
        saved
            .filter(|path| muxel_core::stored_claude_session_path(home, path, id))
            .map_or_else(
                || muxel_core::claude_session_path(home, cwd, session),
                Path::to_path_buf,
            ),
    )
}

/// Where Claude went on with a conversation it moved to the background.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ClaudeContinued {
    pub session_id: String,
    pub path: PathBuf,
    pub at: SystemTime,
}

/// Where the conversation in `transcript` goes on, if Claude moved it to the
/// background. It gets a new id there, and a `continued-in` line in the old
/// transcript names it. Claude doesn't document that line. Without it, or if it
/// changes, a pane stays where it was.
///
/// Only as the transcript's last word. Someone can go back to the old
/// conversation later, and a message after the line says they did.
///
/// `Ok(None)` means that it stayed. An error means that muxel can't tell.
pub(crate) fn claude_continued_in(transcript: &Path) -> std::io::Result<Option<ClaudeContinued>> {
    let mut file = std::fs::File::open(transcript)?;
    let len = file.metadata()?.len();
    // Transcripts grow to hundreds of megabytes. The line is at the end, and
    // so, mostly, is a message that settles it.
    for tail in [64 * 1024, 1024 * 1024, 16 * 1024 * 1024] {
        file.seek(SeekFrom::Start(len.saturating_sub(tail)))?;
        let mut bytes = Vec::new();
        (&mut file).take(tail).read_to_end(&mut bytes)?;
        for line in bytes.split(|byte| *byte == b'\n').rev() {
            // The first line can be cut off, and the last still being written.
            let Ok(line) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            match line.get("type").and_then(Value::as_str) {
                Some("user" | "assistant") => return Ok(None),
                Some("continued-in") => return claude_continuation(&line, transcript),
                _ => {}
            }
        }
        if len <= tail {
            return Ok(None);
        }
    }
    Err(std::io::Error::other(
        "no message near the transcript's end",
    ))
}

fn claude_continuation(
    line: &Value,
    transcript: &Path,
) -> std::io::Result<Option<ClaudeContinued>> {
    let text = |key| line.get(key).and_then(Value::as_str);
    let next = text("continuedInSessionId").filter(|id| Uuid::parse_str(id).is_ok());
    let at = text("timestamp").and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
    let (Some(from), Some(next), Some(at)) = (text("sessionId"), next, at) else {
        return Err(std::io::Error::other("unknown form of a continued-in line"));
    };
    // A copied transcript could carry its original's line.
    if transcript.file_stem().and_then(|stem| stem.to_str()) != Some(from) {
        return Ok(None);
    }
    Ok(Some(ClaudeContinued {
        session_id: next.to_owned(),
        path: transcript.with_file_name(format!("{next}.jsonl")),
        at: at.into(),
    }))
}

/// Where Claude went on with `session`, the conversation of a running `pane`, as
/// [`claude_continued_in`] reads it. The transcript doesn't have to be where muxel
/// `expected` it. A `/cd` takes it to another project's folder, and somebody can
/// restore a copy to the old one. With `CLAUDE_CONFIG_DIR` it was never there, and
/// the pane's startup note has the path that Claude gave.
///
/// So the latest move in any of the conversation's transcripts counts, and one that
/// can't be read is an error. No transcript anywhere means that the conversation
/// hasn't had a message, so it stayed.
pub(crate) fn claude_went_on(
    data: &Path,
    pane: Uuid,
    session: &str,
    expected: &Path,
) -> std::io::Result<Option<ClaudeContinued>> {
    let id = Uuid::parse_str(session).map_err(std::io::Error::other)?;
    let mut transcripts = std::collections::BTreeSet::from([expected.to_path_buf()]);
    transcripts.extend(claude_startup_transcript(data, pane, session));
    let stores: std::collections::BTreeSet<_> = transcripts
        .iter()
        .filter_map(|transcript| Some(transcript.parent()?.parent()?.to_path_buf()))
        .collect();
    for projects in stores {
        for transcript in muxel_core::claude_transcripts(&projects, id)? {
            transcripts.insert(transcript?);
        }
    }
    let mut latest: Option<ClaudeContinued> = None;
    for transcript in &transcripts {
        match claude_continued_in(transcript) {
            Ok(next) => latest = latest.into_iter().chain(next).max_by_key(|next| next.at),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(latest)
}

/// Where the conversation in `transcript` went on, one step for each time it
/// moved. A pane resumes the last one.
///
/// It ends before a conversation in `taken`, which another pane has: what comes
/// after that is that pane's. A move from before `entered` doesn't count: the
/// pane went back to the old conversation later. It ends at the last one that Claude
/// can open: the old one still has everything up to there.
pub(crate) fn claude_continuations(
    home: &Path,
    transcript: &Path,
    entered: Option<SystemTime>,
    taken: &std::collections::HashSet<String>,
) -> Vec<ClaudeContinued> {
    let mut steps: Vec<ClaudeContinued> = Vec::new();
    // Two conversations that name each other can't hold a launch up.
    while steps.len() < 16 {
        let from = steps.last().map_or(transcript, |step| &step.path);
        match claude_continued_in(from) {
            Ok(Some(next))
                if next.path.is_file()
                    && !taken.contains(&next.session_id)
                    && entered.is_none_or(|entered| next.at >= entered) =>
            {
                steps.push(next);
            }
            Ok(_) => break,
            Err(error) => {
                log::debug!("could not read whether a Claude conversation moved: {error}");
                break;
            }
        }
    }
    while steps
        .last()
        .is_some_and(|last| !claude_can_open(home, last))
    {
        steps.pop();
    }
    steps
}

/// The `--settings` file that has Claude run muxel's hook whenever it changes
/// conversation, and with `startup` also when it starts one, which only a pane
/// muxel runs directly has a use for (see [`claude_hook_confirms`]).
pub(crate) fn claude_hook_settings(startup: bool) -> Option<String> {
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            log::warn!("could not resolve Muxel executable for Claude session hook: {error}");
            return None;
        }
    };
    let Some(data_dir) = muxel_store::data_dir() else {
        log::warn!("could not resolve Muxel data directory for Claude session hook");
        return None;
    };
    let path = match write_claude_hook_settings_file(&data_dir, &executable, startup) {
        Ok(path) => path,
        Err(error) => {
            log::warn!("could not write Claude session hook settings: {error:#}");
            return None;
        }
    };
    let argument = path.to_string_lossy().into_owned();
    #[cfg(windows)]
    if !windows_batch_arg_is_safe(&argument) {
        log::warn!(
            "Claude hook settings path contains cmd.exe metacharacters; session rebinding is disabled for this pane"
        );
        return None;
    }
    Some(argument)
}

fn claude_hook_settings_for(executable: &Path, startup: bool) -> String {
    let matcher = if startup {
        "startup|resume|clear|fork"
    } else {
        "resume|clear|fork"
    };
    json!({
        "hooks": {
            "SessionStart": [{
                "matcher": matcher,
                "hooks": [{
                    "type": "command",
                    "command": executable.to_string_lossy(),
                    "args": [CLAUDE_HOOK_FLAG],
                    "timeout": 5
                }]
            }]
        }
    })
    .to_string()
}

fn executable_identity(executable: &Path) -> String {
    let mut hasher = DefaultHasher::new();
    executable.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

fn claude_hook_settings_path(data_dir: &Path, executable: &Path, startup: bool) -> PathBuf {
    let extension = if startup { "startup.json" } else { "json" };
    data_dir
        .join(CLAUDE_SETTINGS_DIR)
        .join(format!("{}.{extension}", executable_identity(executable)))
}

fn write_claude_hook_settings_file(
    data_dir: &Path,
    executable: &Path,
    startup: bool,
) -> Result<PathBuf> {
    let path = claude_hook_settings_path(data_dir, executable, startup);
    let parent = path
        .parent()
        .context("Claude hook settings path has no parent")?;
    std::fs::create_dir_all(parent).with_context(|| {
        format!(
            "creating Claude hook settings directory {}",
            parent.display()
        )
    })?;
    let desired = claude_hook_settings_for(executable, startup);
    if std::fs::read_to_string(&path).ok().as_deref() == Some(desired.as_str()) {
        return Ok(path);
    }

    let temp = path.with_extension(format!(
        "json.{}.{}.tmp",
        std::process::id(),
        Uuid::new_v4()
    ));
    std::fs::write(&temp, &desired)
        .with_context(|| format!("writing Claude hook settings {}", temp.display()))?;
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }
    if let Err(error) = std::fs::rename(&temp, &path) {
        // Two pane launches can race. Identical content at the target is success;
        // only remove the uniquely-owned temporary file.
        if std::fs::read_to_string(&path).ok().as_deref() == Some(desired.as_str()) {
            let _ = std::fs::remove_file(&temp);
        } else {
            let _ = std::fs::remove_file(&temp);
            return Err(error)
                .with_context(|| format!("installing Claude hook settings {}", path.display()));
        }
    }
    Ok(path)
}

#[cfg(any(windows, test))]
fn windows_batch_arg_is_safe(value: &str) -> bool {
    !value
        .chars()
        .any(|ch| matches!(ch, '"' | '%' | '&' | '|' | '<' | '>' | '^' | '\r' | '\n'))
}

/// Where the hook writes each pane's record (see [`claude_binding_path`]).
pub(crate) fn claude_binding_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(CLAUDE_BINDING_DIR)
}

pub(crate) fn claude_binding_path(data_dir: &Path, instance_id: Uuid) -> PathBuf {
    claude_binding_dir(data_dir).join(format!("{instance_id}.json"))
}

/// Where the hook writes that this pane's Claude started a new conversation.
/// [`claude_hook_confirms`] reads it as proof that the hook runs at all, and
/// [`claude_went_on`] for the transcript's path. It never changes a pane's binding, so it has a name of its own: another
/// Claude started with the same settings can't rebind the pane by starting, nor
/// replace a record muxel hasn't handled.
fn claude_startup_path(data_dir: &Path, instance_id: Uuid) -> PathBuf {
    claude_binding_dir(data_dir).join(format!("{instance_id}.startup.json"))
}

/// Where Claude said it keeps the transcript of `session`, as it started that
/// conversation in `pane`.
fn claude_startup_transcript(data_dir: &Path, pane: Uuid, session: &str) -> Option<PathBuf> {
    let note = read_claude_record(&claude_startup_path(data_dir, pane)).ok()??;
    let event: Value = serde_json::from_slice(&note.bytes).ok()?;
    let text = |key| event.get(key).and_then(Value::as_str);
    if text("session_id") != Some(session) {
        return None;
    }
    text("transcript_path").map(PathBuf::from)
}

/// Remove a pane's startup note: once the pane is closed for good, and before its
/// next launch. The note is told apart by when it was written, and a clock set
/// back in between would make it look like the new launch's own.
pub(crate) fn clear_claude_startup(data_dir: &Path, instance_id: Uuid) {
    let path = claude_startup_path(data_dir, instance_id);
    if let Err(error) = std::fs::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!(
            "could not remove a Claude startup note {}: {error}",
            path.display()
        );
    }
}

pub(crate) fn write_claude_binding_from_reader(
    data_dir: &Path,
    instance_id: Uuid,
    reader: impl std::io::Read,
) -> Result<()> {
    let mut input = String::new();
    reader
        .take(MAX_HOOK_INPUT_BYTES + 1)
        .read_to_string(&mut input)
        .context("reading Claude SessionStart input")?;
    if input.len() as u64 > MAX_HOOK_INPUT_BYTES {
        bail!("Claude SessionStart input exceeds {MAX_HOOK_INPUT_BYTES} bytes");
    }
    let mut event: Value =
        serde_json::from_str(&input).context("parsing Claude SessionStart input")?;
    let path = if claude_event_source(&event)? == "startup" {
        claude_startup_path(data_dir, instance_id)
    } else {
        validate_claude_event(&event)?;
        claude_binding_path(data_dir, instance_id)
    };
    let recorded_at = SystemTime::now();
    stamp_claude_event(&mut event, Uuid::new_v4(), recorded_at);

    // In one step: a moment without a record would read as no change of
    // conversation (see `claude_hook_confirms`), and a write that failed there
    // would lose the last change too. Patiently, since Claude doesn't run the
    // hook again: a write given up on is a change muxel never hears of. Unless a
    // later change was written meanwhile, which this one must not replace.
    let claimed = claude_claimed_binding_path(data_dir, instance_id);
    muxel_store::write_atomic_patiently(&path, event.to_string().as_bytes(), || {
        !claude_record_is_newer(&path, recorded_at)
            && !claude_record_is_newer(&claimed, recorded_at)
    })
    .map(drop)
    .with_context(|| format!("writing Claude binding {}", path.display()))
}

/// Whether the hook wrote the record at `path` after `recorded_at`. No, if there
/// is none, or none that says when.
fn claude_record_is_newer(path: &Path, recorded_at: SystemTime) -> bool {
    read_claude_record(path)
        .ok()
        .flatten()
        .and_then(|record| serde_json::from_slice::<Value>(&record.bytes).ok())
        .and_then(|event| claude_hook_stamp(&event))
        .is_some_and(|stamp| stamp.recorded_at > recorded_at)
}

/// Check an event that can change its pane's binding.
fn validate_claude_event(event: &Value) -> Result<()> {
    let source = claude_event_source(event)?;
    if !matches!(source, "resume" | "clear" | "fork") {
        bail!("unexpected Claude SessionStart source {source:?}");
    }
    Ok(())
}

/// The source of a well-formed `SessionStart` event.
fn claude_event_source(event: &Value) -> Result<&str> {
    if event.get("hook_event_name").and_then(Value::as_str) != Some("SessionStart") {
        bail!("expected a Claude SessionStart event");
    }
    let source = event
        .get("source")
        .and_then(Value::as_str)
        .context("Claude SessionStart event has no source")?;
    let session_id = event
        .get("session_id")
        .and_then(Value::as_str)
        .context("Claude SessionStart event has no session_id")?;
    Uuid::parse_str(session_id).context("Claude SessionStart session_id is not a UUID")?;
    let transcript = event
        .get("transcript_path")
        .and_then(Value::as_str)
        .context("Claude SessionStart event has no transcript_path")?;
    let expected_name = format!("{session_id}.jsonl");
    if Path::new(transcript)
        .file_name()
        .and_then(|name| name.to_str())
        != Some(expected_name.as_str())
    {
        bail!("Claude transcript filename does not match session_id");
    }
    let cwd = event
        .get("cwd")
        .and_then(Value::as_str)
        .context("Claude SessionStart event has no cwd")?;
    if !Path::new(cwd).is_absolute() || !Path::new(transcript).is_absolute() {
        bail!("Claude SessionStart paths must be absolute");
    }
    Ok(source)
}

fn stamp_claude_event(event: &mut Value, nonce: Uuid, recorded_at: SystemTime) {
    let micros = recorded_at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as u64);
    if let Some(event) = event.as_object_mut() {
        event.insert(
            HOOK_STAMP_FIELD.to_string(),
            json!({ "nonce": nonce.to_string(), "recorded_at_us": micros }),
        );
    }
}

fn claude_hook_stamp(event: &Value) -> Option<ClaudeHookStamp> {
    let stamp = event.get(HOOK_STAMP_FIELD)?;
    let nonce = Uuid::parse_str(stamp.get("nonce")?.as_str()?).ok()?;
    let micros = stamp.get("recorded_at_us")?.as_u64()?;
    Some(ClaudeHookStamp {
        nonce,
        recorded_at: SystemTime::UNIX_EPOCH + Duration::from_micros(micros),
    })
}

/// The pane's binding record, if one is present and valid.
#[cfg(test)]
fn read_claude_binding(data_dir: &Path, instance_id: Uuid, home: &Path) -> Option<ClaudeBinding> {
    claude_binding_from_record(
        &std::fs::read(claude_binding_path(data_dir, instance_id)).ok()?,
        home,
    )
}

/// Whether a binding record isn't a Claude `SessionStart` event the hook would
/// write, so no later read can validate it. A well-formed record that fails
/// [`claude_binding_from_record`] may validate later (`/clear` before Claude
/// creates the project directory), or never: Claude's store lives elsewhere
/// (`CLAUDE_CONFIG_DIR`), or a resumed transcript was deleted. Such a record is
/// read again on each poll until a newer one supersedes it.
pub(crate) fn claude_record_is_malformed(record: &[u8]) -> bool {
    serde_json::from_slice::<Value>(record)
        .ok()
        .is_none_or(|event| validate_claude_event(&event).is_err())
}

/// Parse and validate one read of a binding record. The session id, its
/// transcript and the hook's stamp all come from the same bytes.
pub(crate) fn claude_binding_from_record(record: &[u8], home: &Path) -> Option<ClaudeBinding> {
    let event: Value = serde_json::from_slice(record).ok()?;
    validate_claude_event(&event).ok()?;
    let session_id = event.get("session_id")?.as_str()?;
    let source = event.get("source")?.as_str()?;
    let transcript = Path::new(event.get("transcript_path")?.as_str()?);
    let projects = home.join(".claude").join("projects").canonicalize().ok()?;
    let expected_name = format!("{session_id}.jsonl");
    if transcript.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return None;
    }

    // `/clear` and `/fork` may announce the new UUID before Claude writes its
    // first transcript record. Validate the existing project directory in that
    // case; resumed sessions must already have a real transcript.
    let project = transcript.parent()?.canonicalize().ok()?;
    if project.parent()? != projects {
        return None;
    }
    match transcript.canonicalize() {
        Ok(resolved) if resolved.is_file() && resolved.parent() == Some(project.as_path()) => {}
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && matches!(source, "clear" | "fork") => {}
        _ => return None,
    }
    Some(ClaudeBinding {
        session_id: session_id.to_string(),
        path: transcript.to_path_buf(),
        cwd: PathBuf::from(event.get("cwd")?.as_str()?),
        from_resume: source == "resume",
        stamp: claude_hook_stamp(&event),
    })
}

/// A binding record muxel has claimed: its bytes, read once, and its write
/// time (an older muxel's hook didn't stamp its record).
/// Immutable worker input. Reading it does not claim or acknowledge the hook.
pub(crate) struct ClaudeBindingSnapshot {
    pub bytes: Vec<u8>,
    pub modified: Option<SystemTime>,
}

/// Validate a pending claim before a newer shared hook, without changing either.
/// Read bytes and modification time from the same open file. `Ok(None)` means
/// neither name exists; an error means a record may exist but couldn't be read
/// (on Windows, another process holding it open without sharing).
pub(crate) fn read_pending_claude_binding(
    data_dir: &Path,
    instance_id: Uuid,
) -> std::io::Result<Option<ClaudeBindingSnapshot>> {
    let opened = match std::fs::File::open(claude_claimed_binding_path(data_dir, instance_id)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::File::open(claude_binding_path(data_dir, instance_id))
        }
        claimed => claimed,
    };
    let mut file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let modified = file
        .metadata()
        .and_then(|metadata| metadata.modified())
        .ok();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(ClaudeBindingSnapshot { bytes, modified }))
}

pub(crate) struct ClaimedClaudeRecord {
    path: PathBuf,
    /// The shared path, where the hook writes the pane's next record.
    shared: PathBuf,
    pub bytes: Vec<u8>,
    pub modified: Option<SystemTime>,
}

impl ClaimedClaudeRecord {
    pub(crate) fn identity(&self) -> String {
        claude_record_identity(&self.bytes, self.modified)
    }

    /// Whether the hook has written a newer record since this one was claimed.
    fn superseded(&self) -> Result<bool> {
        self.shared
            .try_exists()
            .context("check for a newer Claude conversation binding")
    }
}

/// Where a pane's binding record moves while muxel handles it. The hook never
/// writes this name, so a record it writes meanwhile lands at the shared path.
fn claude_claimed_binding_path(data_dir: &Path, instance_id: Uuid) -> PathBuf {
    data_dir
        .join(CLAUDE_BINDING_DIR)
        .join(format!("{instance_id}.claimed.json"))
}

/// Claim the pane's next binding record: one claimed before whose handling
/// failed, else the shared record, moved to the claimed name by an atomic
/// rename. Renaming keeps its write time.
pub(crate) fn claim_claude_binding(
    data_dir: &Path,
    instance_id: Uuid,
) -> Option<ClaimedClaudeRecord> {
    try_claim_claude_binding(data_dir, instance_id)
        .ok()
        .flatten()
}

fn try_claim_claude_binding(
    data_dir: &Path,
    instance_id: Uuid,
) -> Result<Option<ClaimedClaudeRecord>> {
    let path = claude_claimed_binding_path(data_dir, instance_id);
    let shared = claude_binding_path(data_dir, instance_id);
    if !path.try_exists()? {
        match std::fs::rename(&shared, &path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("claim Claude conversation binding"),
        }
    }
    let bytes = std::fs::read(&path).context("read claimed Claude conversation binding")?;
    let modified = std::fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .ok();
    Ok(Some(ClaimedClaudeRecord {
        path,
        shared,
        bytes,
        modified,
    }))
}

/// What prelaunch recovery's handler did with one claimed record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecoveredClaudeRecord {
    /// Adopted and saved, or nothing to adopt: it names the saved
    /// conversation. Acknowledge it.
    Handled,
    /// It isn't adopted now (see [`defer_claude_binding`]). Recovery keeps it
    /// only while the process that wrote it survives the launch.
    NotYet,
}

/// Drain pending records before choosing launch arguments, through the newest.
/// A failed handler leaves its claim intact and stops the launch. A record that
/// can't be adopted yet names a conversation of the process that wrote it. It
/// stays claimed for a later retry, and the launch uses the saved binding, only
/// when `writer_survives` (a reattach to that process's live tmux session),
/// unless the hook has written a newer record, which supersedes it. Any other
/// launch starts a new process, which is in none of the old one's
/// conversations, so the record goes, as one that can never validate does.
///
/// A handled record's binding is already saved, so failing to acknowledge it is
/// logged and the launch goes ahead; the claim stays for a later retry, where it
/// names the saved conversation. Only a newer record waiting behind it stops
/// the launch: it can't be claimed past the stuck one, and launching would
/// resume the conversation it replaced. So do claim and read failures, which
/// leave a pending record unread.
pub(crate) fn recover_claude_bindings_before_resume(
    data_dir: &Path,
    instance_id: Uuid,
    writer_survives: impl FnOnce() -> bool,
    mut adopt: impl FnMut(&ClaimedClaudeRecord) -> Result<RecoveredClaudeRecord>,
) -> Result<()> {
    // Asked only for a record that can't be adopted yet, and at most once: an
    // answer of yes keeps that record and ends recovery.
    let mut writer_survives = Some(writer_survives);
    while let Some(record) = try_claim_claude_binding(data_dir, instance_id)? {
        if adopt(&record)? == RecoveredClaudeRecord::NotYet
            && !claude_record_is_malformed(&record.bytes)
            && !record.superseded()?
            && writer_survives.take().is_some_and(|survives| survives())
        {
            return Ok(());
        }
        match std::fs::remove_file(&record.path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                if record.superseded()? {
                    return Err(error).context("acknowledge recovered Claude conversation");
                }
                log::warn!(
                    "could not acknowledge a recovered Claude conversation; launching with the saved binding: {error}"
                );
                return Ok(());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Delete a claimed record once it has been handled. Only the claimed file
/// goes; a record the hook has written since waits for the next claim.
pub(crate) fn acknowledge_claude_binding(record: ClaimedClaudeRecord) {
    if let Err(error) = std::fs::remove_file(record.path) {
        log::warn!("could not acknowledge Claude conversation hook record: {error}");
    }
}

/// Keep a claimed record muxel can't adopt yet: its transcript doesn't
/// validate yet (`/clear` can run before Claude creates the project
/// directory), or another pane owns its conversation. The next claim retries
/// it, as a later read retried an unclaimed record, until the hook writes a
/// newer one: that supersedes it, so a record that never validates can't hold
/// back the next. A record that can never validate goes now.
pub(crate) fn defer_claude_binding(record: ClaimedClaudeRecord) {
    if claude_record_is_malformed(&record.bytes) || record.superseded().unwrap_or(false) {
        acknowledge_claude_binding(record);
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ClaudeLookupBinding {
    pub id: String,
    pub path: PathBuf,
    pub pending_write: bool,
    /// Old producers did not assign each publication a distinct record id.
    pub legacy: bool,
    pub cwd: PathBuf,
    /// When the hook wrote it. An older muxel's hook didn't say, and then this is
    /// the record's own write time.
    pub recorded_at: Option<SystemTime>,
}

pub(crate) type ClaudeHookIdentity = std::result::Result<Option<String>, String>;

pub(crate) struct ClaudeLookupSnapshot {
    pub record: ClaudeHookIdentity,
    pub binding: std::result::Result<Option<ClaudeLookupBinding>, String>,
}

struct ClaudeRecord {
    identity: String,
    bytes: Vec<u8>,
    modified: Option<SystemTime>,
}

fn read_claude_record(path: &Path) -> std::result::Result<Option<ClaudeRecord>, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let modified = file
        .metadata()
        .map_err(|error| error.to_string())?
        .modified()
        .ok();
    let mut bytes = Vec::new();
    file.take(MAX_HOOK_INPUT_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_HOOK_INPUT_BYTES {
        return Err(format!(
            "Claude hook record exceeds {MAX_HOOK_INPUT_BYTES} bytes"
        ));
    }
    Ok(Some(ClaudeRecord {
        identity: claude_record_identity(&bytes, modified),
        bytes,
        modified,
    }))
}

fn claude_record_identity(bytes: &[u8], modified: Option<SystemTime>) -> String {
    let (sign, time) = match modified.map(|time| time.duration_since(std::time::UNIX_EPOCH)) {
        None => (0_u8, std::time::Duration::ZERO),
        Some(Ok(time)) => (1, time),
        Some(Err(error)) => (2, error.duration()),
    };
    let mut hash = Sha256::new();
    hash.update(b"muxel-claude-hook-v1\0");
    hash.update([sign]);
    hash.update(time.as_secs().to_le_bytes());
    hash.update(time.subsec_nanos().to_le_bytes());
    hash.update(bytes);
    format!("v1:{:x}", hash.finalize())
}

/// A bounded own-data receipt check. Transcript validation stays on the worker.
pub(crate) fn claude_hook_identity(data: &Path, pane: Uuid) -> ClaudeHookIdentity {
    let record = match read_claude_record(&claude_claimed_binding_path(data, pane))? {
        Some(record) => Some(record),
        None => read_claude_record(&claude_binding_path(data, pane))?,
    };
    Ok(record.map(|record| record.identity))
}

/// The last hook record muxel handled during a pane's launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HandledClaudeRecord {
    /// [`ClaimedClaudeRecord::identity`].
    pub identity: String,
    /// The conversation it named, which the pane's stored one can stop being: a
    /// peer's layout can replace that while Claude runs on.
    pub session_id: String,
    /// When the hook wrote it. An earlier launch's record can still be there to
    /// handle, if muxel couldn't delete it then.
    pub recorded_at: Option<SystemTime>,
}

impl HandledClaudeRecord {
    pub(crate) fn new(identity: String, binding: &ClaudeBinding) -> Self {
        Self {
            identity,
            session_id: binding.session_id.clone(),
            recorded_at: binding.stamp.map(|stamp| stamp.recorded_at),
        }
    }
}

/// Whether muxel's hook, running in the Claude that started at `launched_at`,
/// still leaves that Claude in `session_id`, the pane's conversation. `handled`
/// is the last record muxel handled during this launch.
///
/// It takes proof that the hook runs, not just silence: with Claude's hooks
/// turned off, a `/clear` leaves no record either. The proof is a handled record
/// of `session_id` that this launch wrote, or the hook's note that Claude started
/// it. Any record not handled yet may name another conversation. An error means
/// one may be there but can't be read.
pub(crate) fn claude_hook_confirms(
    data: &Path,
    pane: Uuid,
    session_id: &str,
    launched_at: SystemTime,
    handled: Option<&HandledClaudeRecord>,
) -> std::result::Result<bool, String> {
    // The shared name first: muxel claims a record by renaming it, so one
    // renamed between these two reads is still found.
    for path in [
        claude_binding_path(data, pane),
        claude_claimed_binding_path(data, pane),
    ] {
        if read_claude_record(&path)?
            .is_some_and(|record| handled.is_none_or(|h| h.identity != record.identity))
        {
            return Ok(false);
        }
    }
    let from_launch = |at: SystemTime| at >= launched_at;
    if let Some(handled) = handled.filter(|h| h.recorded_at.is_some_and(from_launch)) {
        return Ok(handled.session_id == session_id);
    }
    let Some(startup) = read_claude_record(&claude_startup_path(data, pane))? else {
        return Ok(false);
    };
    let Ok(event) = serde_json::from_slice::<Value>(&startup.bytes) else {
        return Ok(false);
    };
    Ok(
        event.get("session_id").and_then(Value::as_str) == Some(session_id)
            && claude_hook_stamp(&event).is_some_and(|stamp| from_launch(stamp.recorded_at)),
    )
}

/// One directory snapshot, including no file opens for panes without a record.
/// Keep records after async reads: deleting by name could erase a newer hook.
pub(crate) fn claude_bindings_for_batch(
    data_dir: &Path,
    panes: &std::collections::HashSet<Uuid>,
    home: &Path,
) -> std::io::Result<std::collections::HashMap<Uuid, ClaudeLookupSnapshot>> {
    let mut result = std::collections::HashMap::new();
    #[cfg(test)]
    BINDING_BATCH_OPERATIONS.with_borrow_mut(|ops| ops.push("directory"));
    let entries = match std::fs::read_dir(data_dir.join(CLAUDE_BINDING_DIR)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(result),
        Err(error) => return Err(error),
    };
    let mut selected = std::collections::HashMap::<Uuid, (bool, PathBuf)>::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some((id, claimed)) = name.to_str().and_then(|name| {
            let stem = name.strip_suffix(".json")?;
            let claimed = stem.ends_with(".claimed");
            let id = if claimed {
                stem.strip_suffix(".claimed")?
            } else {
                stem
            };
            Some((Uuid::parse_str(id).ok()?, claimed))
        }) else {
            continue;
        };
        if !panes.contains(&id) {
            continue;
        }
        if claimed || !selected.contains_key(&id) {
            selected.insert(id, (claimed, entry.path()));
        }
    }
    let mut projects = None;
    for (id, (_, path)) in selected {
        #[cfg(test)]
        BINDING_BATCH_OPERATIONS.with_borrow_mut(|ops| ops.push("read"));
        let snapshot = match read_claude_record(&path) {
            Ok(None) => continue,
            Err(error) => ClaudeLookupSnapshot {
                record: Err(error.clone()),
                binding: Err(error),
            },
            Ok(Some(record)) => {
                let binding = match serde_json::from_slice(&record.bytes) {
                    Err(_) => Ok(None),
                    Ok(event) => {
                        let projects = projects
                            .get_or_insert_with(|| home.join(".claude/projects").canonicalize());
                        match projects {
                            Ok(projects) => {
                                Ok(validated_claude_binding(event, projects, record.modified))
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                            Err(error) => Err(error.to_string()),
                        }
                    }
                };
                ClaudeLookupSnapshot {
                    record: Ok(Some(record.identity)),
                    binding,
                }
            }
        };
        result.insert(id, snapshot);
    }
    Ok(result)
}

fn validated_claude_binding(
    event: Value,
    projects: &Path,
    modified: Option<SystemTime>,
) -> Option<ClaudeLookupBinding> {
    validate_claude_event(&event).ok()?;
    let session_id = event.get("session_id")?.as_str()?;
    let source = event.get("source")?.as_str()?;
    let transcript = Path::new(event.get("transcript_path")?.as_str()?);
    let expected_name = format!("{session_id}.jsonl");
    if transcript.file_name().and_then(|name| name.to_str()) != Some(expected_name.as_str()) {
        return None;
    }

    // `/clear` and `/fork` may announce the new UUID before Claude writes its
    // first transcript record. Validate the existing project directory in that
    // case; resumed sessions must already have a real transcript, there or where
    // a `/cd` has taken it since.
    let project = transcript.parent()?.canonicalize().ok()?;
    if project.parent()? != projects {
        return None;
    }
    let mut path = transcript.to_path_buf();
    let pending_write = match transcript.canonicalize() {
        Ok(resolved) if resolved.is_file() && resolved.parent() == Some(project.as_path()) => false,
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && matches!(source, "clear" | "fork") =>
        {
            true
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let id = Uuid::parse_str(session_id).ok()?;
            let copies = muxel_core::claude_transcripts(transcript.parent()?.parent()?, id).ok()?;
            let copies: Vec<PathBuf> = copies.collect::<Result<_, _>>().ok()?;
            // The one that Claude went on from last, or else the last one written.
            path = copies.into_iter().max_by_key(|copy| {
                let moved = claude_continued_in(copy).ok().flatten().map(|next| next.at);
                let written = std::fs::metadata(copy).and_then(|file| file.modified());
                (moved, written.ok())
            })?;
            false
        }
        _ => return None,
    };
    let stamp = claude_hook_stamp(&event);
    Some(ClaudeLookupBinding {
        id: session_id.to_string(),
        path,
        pending_write,
        legacy: stamp.is_none()
            && event
                .get("muxel_record_id")
                .and_then(Value::as_str)
                .and_then(|id| Uuid::parse_str(id).ok())
                .is_none(),
        cwd: PathBuf::from(event.get("cwd")?.as_str()?),
        recorded_at: stamp.map(|stamp| stamp.recorded_at).or(modified),
    })
}

#[cfg(test)]
thread_local! {
    static BINDING_BATCH_OPERATIONS: std::cell::RefCell<Vec<&'static str>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxel_core::tmux::Socket;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("muxel-claude-binding-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Run the hook as Claude does on `/resume <session_id>` in `cwd`.
    fn resume_hook(data: &Path, home: &Path, cwd: &Path, instance_id: Uuid, session_id: &str) {
        let transcript = muxel_core::claude_session_path(home, cwd, session_id);
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, "{}\n").unwrap();
        let event = json!({
            "session_id": session_id,
            "transcript_path": transcript,
            "cwd": cwd,
            "hook_event_name": "SessionStart",
            "source": "resume"
        });
        write_claude_binding_from_reader(
            data,
            instance_id,
            std::io::Cursor::new(event.to_string()),
        )
        .unwrap();
    }

    #[test]
    fn claimed_hook_precedes_new_shared_record_in_launch_batch() {
        let root = temp_dir();
        let data = root.join("data");
        let home = root.join("home");
        let cwd = root.join("project");
        let pane = Uuid::new_v4();
        let first = Uuid::new_v4().to_string();
        let second = Uuid::new_v4().to_string();
        resume_hook(&data, &home, &cwd, pane, &first);
        let first_receipt = claude_hook_identity(&data, pane).unwrap();
        let claimed = claim_claude_binding(&data, pane).unwrap();
        resume_hook(&data, &home, &cwd, pane, &second);

        let snapshots =
            claude_bindings_for_batch(&data, &std::collections::HashSet::from([pane]), &home)
                .unwrap();
        let snapshot = snapshots.get(&pane).unwrap();
        assert_eq!(snapshot.record, Ok(first_receipt.clone()));
        let binding = snapshot.binding.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(binding.id, first);
        assert!(!binding.legacy);
        assert_eq!(claude_hook_identity(&data, pane), Ok(first_receipt));
        drop(claimed);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn claimed_session(record: &ClaimedClaudeRecord, home: &Path) -> String {
        claude_binding_from_record(&record.bytes, home)
            .unwrap()
            .session_id
    }

    /// The receipt identity of the pane's pending record, as a claim reads it.
    fn pending_receipt(data: &Path, pane: Uuid) -> String {
        claude_hook_identity(data, pane).unwrap().unwrap()
    }

    struct PendingResume {
        root: PathBuf,
        data: PathBuf,
        home: PathBuf,
        workspace_path: PathBuf,
        instance_id: Uuid,
        old_id: String,
        new_id: String,
    }

    impl PendingResume {
        fn new() -> Self {
            let root = temp_dir();
            let data = root.join("data");
            let home = root.join("home");
            let cwd = root.join("project");
            let mut instance = muxel_core::Instance::from_preset(
                Uuid::new_v4(),
                &muxel_core::AgentPreset::claude(),
            );
            let instance_id = instance.id;
            let old_id = Uuid::new_v4().to_string();
            let new_id = Uuid::new_v4().to_string();
            instance.session_id = Some(old_id.clone());
            instance.session_started = true;
            let mut workspace = muxel_core::Workspace::default();
            workspace.instances.push(instance);
            let workspace_path = root.join("workspace.json");
            muxel_store::save_workspace_to(&workspace_path, &workspace).unwrap();
            resume_hook(&data, &home, &cwd, instance_id, &old_id);
            drop(claim_claude_binding(&data, instance_id).unwrap());
            resume_hook(&data, &home, &cwd, instance_id, &new_id);
            Self {
                root,
                data,
                home,
                workspace_path,
                instance_id,
                old_id,
                new_id,
            }
        }

        fn workspace(&self) -> muxel_core::Workspace {
            muxel_store::load_workspace_from(&self.workspace_path).unwrap()
        }

        /// The production handler's outcomes: a record that doesn't validate
        /// yet isn't adopted yet; any other is saved, then handled.
        fn persist_record(
            &self,
            workspace: &mut muxel_core::Workspace,
            record: &ClaimedClaudeRecord,
        ) -> Result<RecoveredClaudeRecord> {
            let Some(binding) = claude_binding_from_record(&record.bytes, &self.home) else {
                return Ok(RecoveredClaudeRecord::NotYet);
            };
            let instance = workspace.instance_mut(self.instance_id).unwrap();
            instance.session_id = Some(binding.session_id);
            instance.session_started = true;
            muxel_store::save_workspace_to(&self.workspace_path, workspace)?;
            Ok(RecoveredClaudeRecord::Handled)
        }

        fn saved_id(&self) -> Option<String> {
            self.workspace()
                .instance(self.instance_id)
                .unwrap()
                .session_id
                .clone()
        }

        /// Run the hook as Claude does on `/clear`, which can announce the new
        /// conversation before Claude creates its project directory.
        fn clear_hook(&self, session_id: &str, cwd: &Path) {
            let transcript = muxel_core::claude_session_path(&self.home, cwd, session_id);
            let event = json!({
                "session_id": session_id,
                "transcript_path": transcript,
                "cwd": cwd,
                "hook_event_name": "SessionStart",
                "source": "clear"
            });
            write_claude_binding_from_reader(
                &self.data,
                self.instance_id,
                std::io::Cursor::new(event.to_string()),
            )
            .unwrap();
        }

        /// Drain the old record, leaving nothing pending.
        fn drain(&self) {
            let mut workspace = self.workspace();
            recover_claude_bindings_before_resume(
                &self.data,
                self.instance_id,
                || false,
                |record| self.persist_record(&mut workspace, record),
            )
            .unwrap();
            assert!(claim_claude_binding(&self.data, self.instance_id).is_none());
        }

        fn resume_args(&self, workspace: &muxel_core::Workspace) -> Vec<String> {
            muxel_core::session_resume_args(
                &muxel_core::AgentPreset::claude(),
                workspace.instance(self.instance_id).unwrap(),
            )
            .unwrap()
        }
    }

    impl Drop for PendingResume {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn prelaunch_recovery_selects_newer_binding_after_a_claimed_record() {
        let pending = PendingResume::new();
        let mut workspace = pending.workspace();
        let adoptable = || unreachable!("asked whether a record it adopts survives");
        recover_claude_bindings_before_resume(
            &pending.data,
            pending.instance_id,
            adoptable,
            |record| pending.persist_record(&mut workspace, record),
        )
        .unwrap();
        assert_eq!(
            pending.resume_args(&workspace),
            vec!["--resume".to_string(), pending.new_id.clone()]
        );
        assert_eq!(
            pending.resume_args(&pending.workspace()),
            pending.resume_args(&workspace)
        );
        assert!(claim_claude_binding(&pending.data, pending.instance_id).is_none());
    }

    #[test]
    fn prelaunch_recovery_stops_on_a_partial_persistence_failure() {
        let pending = PendingResume::new();
        let mut workspace = pending.workspace();
        let mut handled = Vec::new();
        let result = recover_claude_bindings_before_resume(
            &pending.data,
            pending.instance_id,
            || false,
            |record| {
                let session = claimed_session(record, &pending.home);
                handled.push(session.clone());
                if session == pending.new_id {
                    bail!("simulated workspace save failure");
                }
                pending.persist_record(&mut workspace, record)
            },
        );
        assert!(
            result.is_err(),
            "failed recovery must prevent launch argument selection"
        );
        assert_eq!(
            handled,
            vec![pending.old_id.clone(), pending.new_id.clone()]
        );
        assert_eq!(
            pending
                .workspace()
                .instance(pending.instance_id)
                .unwrap()
                .session_id
                .as_deref(),
            Some(pending.old_id.as_str())
        );
        let retry = claim_claude_binding(&pending.data, pending.instance_id).unwrap();
        assert_eq!(claimed_session(&retry, &pending.home), pending.new_id);
        drop(retry);
        recover_claude_bindings_before_resume(
            &pending.data,
            pending.instance_id,
            || false,
            |record| pending.persist_record(&mut workspace, record),
        )
        .unwrap();
        assert_eq!(
            pending.resume_args(&workspace),
            vec!["--resume".to_string(), pending.new_id.clone()]
        );
    }

    /// Make a claimed record impossible to acknowledge: a directory takes its
    /// place, which `remove_file` refuses on every platform.
    fn block_acknowledgement(record: &ClaimedClaudeRecord) -> Result<()> {
        std::fs::remove_file(&record.path)?;
        std::fs::create_dir(&record.path)?;
        Ok(())
    }

    #[test]
    fn prelaunch_recovery_stops_if_a_newer_record_waits_behind_a_failed_acknowledgement() {
        let pending = PendingResume::new();
        let mut workspace = pending.workspace();
        let mut handled = 0;
        let result = recover_claude_bindings_before_resume(
            &pending.data,
            pending.instance_id,
            || false,
            |record| {
                handled += 1;
                let outcome = pending.persist_record(&mut workspace, record)?;
                block_acknowledgement(record)?;
                Ok(outcome)
            },
        );
        // The newer record can't be claimed past the stuck one, and the saved
        // binding is the conversation it replaced.
        assert!(result.unwrap_err().to_string().contains("acknowledge"));
        assert_eq!(handled, 1);
        assert_eq!(pending.saved_id(), Some(pending.old_id.clone()));
        assert!(claude_binding_path(&pending.data, pending.instance_id).exists());
    }

    #[test]
    fn prelaunch_recovery_launches_after_failing_to_acknowledge_a_saved_binding() {
        let pending = PendingResume::new();
        pending.drain();
        let cwd = pending.root.join("project");
        let newest = Uuid::new_v4().to_string();
        resume_hook(
            &pending.data,
            &pending.home,
            &cwd,
            pending.instance_id,
            &newest,
        );
        let mut workspace = pending.workspace();
        let mut handled = 0;
        recover_claude_bindings_before_resume(
            &pending.data,
            pending.instance_id,
            || false,
            |record| {
                handled += 1;
                let outcome = pending.persist_record(&mut workspace, record)?;
                block_acknowledgement(record)?;
                Ok(outcome)
            },
        )
        .expect("a saved binding whose record can't be removed still launches");
        assert_eq!(handled, 1, "the stuck claim isn't retried in a loop");
        assert_eq!(
            pending.resume_args(&pending.workspace()),
            vec!["--resume".to_string(), newest]
        );
    }

    #[test]
    fn prelaunch_recovery_keeps_an_unadoptable_record_only_for_its_live_writer() {
        let pending = PendingResume::new();
        pending.drain();
        // `/clear` before Claude has created the cwd's project directory.
        let cwd = pending.root.join("fresh-project");
        let cleared = Uuid::new_v4().to_string();
        pending.clear_hook(&cleared, &cwd);
        let recover = |writer_survives: bool| {
            let mut workspace = pending.workspace();
            recover_claude_bindings_before_resume(
                &pending.data,
                pending.instance_id,
                || writer_survives,
                |record| pending.persist_record(&mut workspace, record),
            )
        };
        // Reattaching the live tmux session that wrote it keeps it for a retry.
        recover(true).expect("launch goes ahead with the saved binding");
        assert_eq!(pending.saved_id(), Some(pending.new_id.clone()));
        let kept = claim_claude_binding(&pending.data, pending.instance_id)
            .expect("the record is kept for a retry");
        assert_eq!(claude_binding_from_record(&kept.bytes, &pending.home), None);
        drop(kept);
        // Once the directory exists, that process's record validates.
        let transcript = muxel_core::claude_session_path(&pending.home, &cwd, &cleared);
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        recover(true).unwrap();
        assert_eq!(pending.saved_id(), Some(cleared));
        assert!(claim_claude_binding(&pending.data, pending.instance_id).is_none());
    }

    #[test]
    fn a_fresh_process_never_inherits_its_predecessors_unadoptable_record() {
        let pending = PendingResume::new();
        pending.drain();
        // A direct pane in a new directory: `/clear` names C before Claude
        // creates the project directory, then the pane restarts untouched.
        let cwd = pending.root.join("fresh-project");
        let cleared = Uuid::new_v4().to_string();
        pending.clear_hook(&cleared, &cwd);
        let mut workspace = pending.workspace();
        recover_claude_bindings_before_resume(
            &pending.data,
            pending.instance_id,
            || false,
            |record| pending.persist_record(&mut workspace, record),
        )
        .unwrap();
        assert_eq!(pending.saved_id(), Some(pending.new_id.clone()));
        // The new process writes its own transcript in that directory, which
        // would make C's record validate. Nothing is left to adopt it.
        let transcript = muxel_core::claude_session_path(&pending.home, &cwd, &cleared);
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        assert!(
            read_pending_claude_binding(&pending.data, pending.instance_id)
                .unwrap()
                .is_none()
        );

        // `/resume X` while a sibling owns X: not adoptable yet, and gone once
        // the pane relaunches, so a later release of X never rebinds it.
        let owned = Uuid::new_v4().to_string();
        resume_hook(
            &pending.data,
            &pending.home,
            &pending.root.join("project"),
            pending.instance_id,
            &owned,
        );
        let sibling_owns = |_: &ClaimedClaudeRecord| Ok(RecoveredClaudeRecord::NotYet);
        recover_claude_bindings_before_resume(
            &pending.data,
            pending.instance_id,
            || true,
            sibling_owns,
        )
        .unwrap();
        assert!(
            claim_claude_binding(&pending.data, pending.instance_id).is_some(),
            "a live writer keeps it"
        );
        recover_claude_bindings_before_resume(
            &pending.data,
            pending.instance_id,
            || false,
            sibling_owns,
        )
        .unwrap();
        assert!(
            read_pending_claude_binding(&pending.data, pending.instance_id)
                .unwrap()
                .is_none()
        );
        assert_eq!(pending.saved_id(), Some(pending.new_id.clone()));
    }

    #[test]
    fn a_kept_record_gives_way_to_a_newer_one_and_a_malformed_one_goes() {
        let pending = PendingResume::new();
        pending.drain();
        let cwd = pending.root.join("fresh-project");
        pending.clear_hook(&Uuid::new_v4().to_string(), &cwd);
        // The recurring reader claims it and can't adopt it yet.
        defer_claude_binding(claim_claude_binding(&pending.data, pending.instance_id).unwrap());
        assert!(claim_claude_binding(&pending.data, pending.instance_id).is_some());
        // `/resume` before the cleared conversation ever validated: the newer
        // record supersedes the kept one.
        let resumed = Uuid::new_v4().to_string();
        resume_hook(
            &pending.data,
            &pending.home,
            &pending.root.join("project"),
            pending.instance_id,
            &resumed,
        );
        defer_claude_binding(claim_claude_binding(&pending.data, pending.instance_id).unwrap());
        let next = claim_claude_binding(&pending.data, pending.instance_id).unwrap();
        assert_eq!(claimed_session(&next, &pending.home), resumed);
        acknowledge_claude_binding(next);

        // Prelaunch recovery reaches the newer record the same way.
        pending.clear_hook(&Uuid::new_v4().to_string(), &cwd);
        drop(claim_claude_binding(&pending.data, pending.instance_id).unwrap());
        let newest = Uuid::new_v4().to_string();
        resume_hook(
            &pending.data,
            &pending.home,
            &pending.root.join("project"),
            pending.instance_id,
            &newest,
        );
        let mut workspace = pending.workspace();
        recover_claude_bindings_before_resume(
            &pending.data,
            pending.instance_id,
            || false,
            |record| pending.persist_record(&mut workspace, record),
        )
        .unwrap();
        assert_eq!(pending.saved_id(), Some(newest));
        assert!(claim_claude_binding(&pending.data, pending.instance_id).is_none());

        // A record that isn't a SessionStart event never will be.
        let shared = claude_binding_path(&pending.data, pending.instance_id);
        std::fs::write(&shared, b"not json").unwrap();
        defer_claude_binding(claim_claude_binding(&pending.data, pending.instance_id).unwrap());
        assert!(claim_claude_binding(&pending.data, pending.instance_id).is_none());
        std::fs::write(&shared, b"not json").unwrap();
        pending.drain();
    }

    /// The line Claude Code ends a transcript with as it moves the conversation
    /// to the background, and what can follow it.
    #[test]
    fn a_conversation_goes_on_where_the_end_of_its_transcript_says() {
        let root = temp_dir();
        let [a, b, c] = [(); 3].map(|_| Uuid::new_v4().to_string());
        let at = |id: &str| root.join(format!("{id}.jsonl"));
        let moved = |from: &str, to: &str| {
            json!({"type": "continued-in", "timestamp": "2026-12-24T10:00:00.000Z",
                "sessionId": from, "continuedInSessionId": to})
            .to_string()
        };
        let message = json!({"type": "user", "message": {"content": "hello"}}).to_string();
        let state = json!({"type": "last-prompt", "sessionId": a}).to_string();
        let to_b = moved(&a, &b);
        let read = |lines: &[&String]| {
            let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
            std::fs::write(at(&a), text).unwrap();
            claude_continued_in(&at(&a))
                .unwrap()
                .map(|next| next.session_id)
        };
        assert_eq!(read(&[&message, &state]), None);
        assert_eq!(read(&[&message, &to_b, &state]), Some(b.clone()));
        // Someone went back to the old conversation.
        assert_eq!(read(&[&message, &to_b, &state, &message, &state]), None);
        // A copy of another conversation's transcript.
        assert_eq!(read(&[&message, &moved(&c, &b)]), None);
        // muxel can't tell, which isn't the same as a conversation that stayed: a line
        // from a Claude that writes it differently, and no message near the end.
        let other_form = json!({"type": "continued-in", "sessionId": a}).to_string();
        let far_back = json!({"type": "attachment", "text": "x".repeat(17 << 20)}).to_string();
        for end in [other_form, far_back] {
            std::fs::write(at(&a), format!("{message}\n{end}\n")).unwrap();
            assert!(claude_continued_in(&at(&a)).is_err());
        }
        // More after it than the first look at the end takes in.
        let long = json!({"type": "attachment", "text": "x".repeat(200_000)}).to_string();
        assert_eq!(read(&[&message, &to_b, &long]), Some(b.clone()));

        // It moved again. That one counts once it has a transcript.
        std::fs::write(at(&b), format!("{message}\n{}", moved(&b, &c))).unwrap();
        let steps = |entered: Option<SystemTime>, taken: &[&String]| {
            let taken = taken.iter().map(|id| id.to_string()).collect();
            claude_continuations(&root, &at(&a), entered, &taken)
                .into_iter()
                .map(|step| step.session_id)
                .collect::<Vec<_>>()
        };
        assert_eq!(steps(None, &[]), [b.as_str()]);
        // Before its first message only the background session has it. A folder that is
        // left over, or another session's, doesn't.
        let title = json!({"type": "ai-title", "sessionId": c}).to_string();
        std::fs::write(at(&c), title).unwrap();
        let job = root.join(".claude/jobs").join(&c[..8]);
        std::fs::create_dir_all(&job).unwrap();
        assert_eq!(steps(None, &[]), [b.as_str()]);
        for (session, last) in [(format!("{}{}", &c[..8], &b[8..]), &b), (c.clone(), &c)] {
            let state = json!({"state": "blocked", "sessionId": session}).to_string();
            std::fs::write(job.join("state.json"), state).unwrap();
            assert_eq!(steps(None, &[]).last(), Some(last));
        }
        std::fs::remove_dir_all(&job).unwrap();
        std::fs::write(at(&c), &message).unwrap();
        assert_eq!(steps(None, &[]), [b.as_str(), c.as_str()]);
        // Another pane has one of them. What follows belongs to that pane.
        assert_eq!(steps(None, &[&c]), [b.as_str()]);
        assert!(steps(None, &[&b]).is_empty());
        // The pane came to the old conversation before it moved, or after.
        let moved_at = claude_continued_in(&at(&a)).unwrap().unwrap().at;
        let hour = Duration::from_secs(3600);
        assert_eq!(steps(Some(moved_at - hour), &[]).len(), 2);
        assert!(steps(Some(moved_at + hour), &[]).is_empty());
        // Two that name each other don't hold the launch up.
        std::fs::write(at(&b), moved(&b, &a)).unwrap();
        steps(None, &[]);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hook_settings_use_exec_form_and_every_new_conversation() {
        for (startup, matcher) in [
            (true, "startup|resume|clear|fork"),
            (false, "resume|clear|fork"),
        ] {
            let settings =
                claude_hook_settings_for(Path::new("C:/Program Files/muxel.exe"), startup);
            let value: Value = serde_json::from_str(&settings).unwrap();
            let handler = &value["hooks"]["SessionStart"][0];
            assert_eq!(handler["matcher"], matcher);
            assert_eq!(handler["hooks"][0]["command"], "C:/Program Files/muxel.exe");
            assert_eq!(handler["hooks"][0]["args"][0], CLAUDE_HOOK_FLAG);
            assert_eq!(handler["hooks"][0]["args"].as_array().unwrap().len(), 1);
        }
    }

    #[test]
    fn hook_settings_are_passed_by_batch_safe_file() {
        let root = temp_dir();
        let executable = Path::new("C:/Program Files/muxel.exe");
        let path = write_claude_hook_settings_file(&root, executable, true).unwrap();
        let same_path = write_claude_hook_settings_file(&root, executable, true).unwrap();
        let argument = path.to_string_lossy();
        assert!(windows_batch_arg_is_safe(&argument));
        assert!(!argument.contains("SessionStart"));
        assert_eq!(path, same_path);
        assert_ne!(
            path,
            claude_hook_settings_path(&root, Path::new("C:/Other/muxel.exe"), true)
        );
        // A running Claude reads the file it was given, so the two kinds of pane
        // can't take turns rewriting one.
        assert_ne!(
            path,
            write_claude_hook_settings_file(&root, executable, false).unwrap()
        );

        let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let hook = &value["hooks"]["SessionStart"][0]["hooks"][0];
        assert_eq!(hook["command"], "C:/Program Files/muxel.exe");
        assert_eq!(hook["args"][0], CLAUDE_HOOK_FLAG);
        assert_eq!(hook["args"].as_array().unwrap().len(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn valid_resume_event_accepts_a_transcript_from_another_claude_project() {
        let root = temp_dir();
        let data = root.join("data");
        let home = root.join("home");
        let cwd = root.join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let instance_id = Uuid::new_v4();
        let session_id = Uuid::new_v4().to_string();
        let transcript_cwd = root.join("moved-worktree");
        let transcript = muxel_core::claude_session_path(&home, &transcript_cwd, &session_id);
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, "{}\n").unwrap();
        let event = json!({
            "session_id": session_id,
            "transcript_path": transcript,
            "cwd": cwd,
            "hook_event_name": "SessionStart",
            "source": "resume"
        });
        write_claude_binding_from_reader(
            &data,
            instance_id,
            std::io::Cursor::new(event.to_string()),
        )
        .unwrap();

        assert_eq!(
            read_claude_binding(&data, instance_id, &home)
                .map(|binding| binding.session_id)
                .as_deref(),
            Some(session_id.as_str())
        );

        let outside = root.join(format!("{session_id}.jsonl"));
        std::fs::write(&outside, "{}\n").unwrap();
        let outside_event = json!({
            "session_id": session_id,
            "transcript_path": outside,
            "cwd": cwd,
            "hook_event_name": "SessionStart",
            "source": "resume"
        });
        write_claude_binding_from_reader(
            &data,
            instance_id,
            std::io::Cursor::new(outside_event.to_string()),
        )
        .unwrap();
        assert_eq!(
            read_claude_binding(&data, instance_id, &home).map(|binding| binding.session_id),
            None
        );

        write_claude_binding_from_reader(
            &data,
            instance_id,
            std::io::Cursor::new(event.to_string()),
        )
        .unwrap();
        std::fs::remove_file(&transcript).unwrap();
        assert_eq!(
            read_claude_binding(&data, instance_id, &home).map(|binding| binding.session_id),
            None
        );

        for source in ["clear", "fork"] {
            let pending_event = json!({
                "session_id": session_id,
                "transcript_path": transcript,
                "cwd": cwd,
                "hook_event_name": "SessionStart",
                "source": source
            });
            write_claude_binding_from_reader(
                &data,
                instance_id,
                std::io::Cursor::new(pending_event.to_string()),
            )
            .unwrap();
            assert_eq!(
                read_claude_binding(&data, instance_id, &home)
                    .map(|binding| binding.session_id)
                    .as_deref(),
                Some(session_id.as_str()),
                "{source} should bind before Claude writes the first transcript record"
            );
        }
        let record = claim_claude_binding(&data, instance_id).unwrap();
        acknowledge_claude_binding(record);
        assert!(!claude_binding_path(&data, instance_id).exists());
        assert!(claim_claude_binding(&data, instance_id).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fresh_launch_first_resume_of_its_pinned_id_is_a_switch() {
        let root = temp_dir();
        let data = root.join("data");
        let home = root.join("home");
        let cwd = root.join("project");
        let instance_id = Uuid::new_v4();
        let a = Uuid::new_v4().to_string();

        // A fresh `--session-id A` leaves only its startup note, no record.
        resume_hook(&data, &home, &cwd, instance_id, &a);
        let first = read_claude_binding(&data, instance_id, &home).unwrap();
        assert!(first.stamp.is_some());
        assert!(claude_record_switches(
            &first,
            &pending_receipt(&data, instance_id),
            None,
            Some(a.as_str()),
            false
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fresh_launch_a_to_b_to_a_before_first_poll_is_a_switch() {
        let root = temp_dir();
        let data = root.join("data");
        let home = root.join("home");
        let cwd = root.join("project");
        let instance_id = Uuid::new_v4();
        let a = Uuid::new_v4().to_string();
        let b = Uuid::new_v4().to_string();

        // Both user resumes replace a fresh `--session-id A` between polls.
        resume_hook(&data, &home, &cwd, instance_id, &b);
        resume_hook(&data, &home, &cwd, instance_id, &a);
        let last = read_claude_binding(&data, instance_id, &home).unwrap();
        assert_eq!(last.session_id, a);
        assert!(claude_record_switches(
            &last,
            &pending_receipt(&data, instance_id),
            None,
            Some(a.as_str()),
            false,
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_to_b_to_a_between_polls_reads_as_a_switch() {
        let root = temp_dir();
        let data = root.join("data");
        let home = root.join("home");
        let cwd = root.join("project");
        let instance_id = Uuid::new_v4();
        let a = Uuid::new_v4().to_string();
        let b = Uuid::new_v4().to_string();
        let resume = |session_id: &str| resume_hook(&data, &home, &cwd, instance_id, session_id);

        // `claude --resume A` runs the hook as it launches, naming A.
        let before = SystemTime::now();
        resume(&a);
        let first = read_claude_binding(&data, instance_id, &home).unwrap();
        let stamp = first.stamp.expect("the hook stamps its record");
        let first_identity = pending_receipt(&data, instance_id);
        assert!(before <= stamp.recorded_at && stamp.recorded_at <= SystemTime::now());
        assert!(!claude_record_switches(
            &first,
            &first_identity,
            None,
            Some(a.as_str()),
            true
        ));

        // `/resume B` and then `/resume A`, both before muxel's next read.
        resume(&b);
        resume(&a);
        let last = read_claude_binding(&data, instance_id, &home).unwrap();
        assert_eq!(last.session_id, a);
        let last_identity = pending_receipt(&data, instance_id);
        assert!(
            claude_record_switches(
                &last,
                &last_identity,
                Some(first_identity.as_str()),
                Some(a.as_str()),
                true,
            ),
            "a record muxel hasn't seen is a switch, whatever it names"
        );
        // The same record read again, because removing it failed, is not.
        assert!(!claude_record_switches(
            &last,
            &last_identity,
            Some(last_identity.as_str()),
            Some(a.as_str()),
            true
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_a_pre_submission_resume_receipt_confirms_the_resumed_launch() {
        let launched_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1);
        let receipt_at = launched_at + Duration::from_millis(10);
        let submitted_at = receipt_at + Duration::from_millis(10);
        let binding = ClaudeBinding {
            session_id: Uuid::new_v4().to_string(),
            // Transcript metadata is independent of this receipt timing rule.
            path: PathBuf::new(),
            cwd: PathBuf::new(),
            from_resume: true,
            stamp: Some(ClaudeHookStamp {
                nonce: Uuid::new_v4(),
                recorded_at: receipt_at,
            }),
        };
        // Any receipt identity this launch hasn't seen.
        let identity = "unseen receipt";
        for (receipt, resumed, submission, expected) in [
            (Some(receipt_at), true, None, true),
            (Some(receipt_at), true, Some(submitted_at), true),
            (Some(receipt_at), false, None, false),
            (None, true, None, false),
            (
                Some(launched_at - Duration::from_millis(1)),
                true,
                None,
                false,
            ),
            (Some(receipt_at), true, Some(receipt_at), false),
            (Some(receipt_at), true, Some(launched_at), false),
        ] {
            let confirms =
                claude_receipt_confirms_launch(&binding, receipt, launched_at, resumed, submission);
            assert_eq!(confirms, expected);
            assert_eq!(
                claude_record_switches(
                    &binding,
                    identity,
                    None,
                    Some(&binding.session_id),
                    confirms,
                ),
                !expected,
                "only a proven receipt may preserve the same-ID runtime binding",
            );
        }
        let clear = ClaudeBinding {
            from_resume: false,
            ..binding
        };
        assert!(!claude_receipt_confirms_launch(
            &clear,
            Some(receipt_at),
            launched_at,
            true,
            Some(submitted_at),
        ));
    }

    #[test]
    fn an_older_hooks_same_id_record_switches_once() {
        let root = temp_dir();
        let data = root.join("data");
        let home = root.join("home");
        let cwd = root.join("project");
        let instance_id = Uuid::new_v4();
        let session_id = Uuid::new_v4().to_string();
        let transcript = muxel_core::claude_session_path(&home, &cwd, &session_id);
        std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        std::fs::write(&transcript, "{}\n").unwrap();
        // An older muxel's hook wrote Claude's event as it came.
        let path = claude_binding_path(&data, instance_id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let event = json!({
            "session_id": session_id,
            "transcript_path": transcript,
            "cwd": cwd,
            "hook_event_name": "SessionStart",
            "source": "resume"
        });
        std::fs::write(&path, event.to_string()).unwrap();
        let written = std::fs::metadata(&path).unwrap().modified().unwrap();

        let record = claim_claude_binding(&data, instance_id).unwrap();
        // Its write time stands in for the stamp; claiming it keeps that.
        assert_eq!(record.modified, Some(written));
        let binding = claude_binding_from_record(&record.bytes, &home).unwrap();
        assert_eq!(binding.stamp, None);
        let current = record.identity();
        // Legacy receipts now retire a same-ID binding too. Retrying that
        // exact claimed record after a failed acknowledgement must not do so again.
        assert!(claude_record_switches(
            &binding,
            &current,
            None,
            Some(session_id.as_str()),
            false,
        ));
        assert!(!claude_record_switches(
            &binding,
            &current,
            Some(current.as_str()),
            Some(session_id.as_str()),
            false
        ));
        let retry = claim_claude_binding(&data, instance_id).unwrap();
        let retry_binding = claude_binding_from_record(&retry.bytes, &home).unwrap();
        assert!(!claude_record_switches(
            &retry_binding,
            &retry.identity(),
            Some(current.as_str()),
            Some(session_id.as_str()),
            false,
        ));
        acknowledge_claude_binding(retry);

        // A later legacy invocation may name the same UUID again. Distinct
        // bytes identify it even if the filesystem's write clock has not advanced.
        std::fs::write(&path, format!("{event}\n")).unwrap();
        let next = claim_claude_binding(&data, instance_id).unwrap();
        let next_binding = claude_binding_from_record(&next.bytes, &home).unwrap();
        assert!(claude_record_switches(
            &next_binding,
            &next.identity(),
            Some(current.as_str()),
            Some(session_id.as_str()),
            false,
        ));
        let other = Uuid::new_v4().to_string();
        assert!(claude_record_switches(
            &binding,
            &current,
            None,
            Some(other.as_str()),
            true
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_record_written_while_muxel_handles_the_last_survives_its_acknowledgement() {
        let root = temp_dir();
        let data = root.join("data");
        let home = root.join("home");
        let cwd = root.join("project");
        let instance_id = Uuid::new_v4();
        let a = Uuid::new_v4().to_string();
        let b = Uuid::new_v4().to_string();

        resume_hook(&data, &home, &cwd, instance_id, &a);
        let claimed = claim_claude_binding(&data, instance_id).unwrap();
        assert_eq!(claimed_session(&claimed, &home), a);
        // The hook runs again between muxel's read and its acknowledgement.
        resume_hook(&data, &home, &cwd, instance_id, &b);
        acknowledge_claude_binding(claimed);

        let next = claim_claude_binding(&data, instance_id).expect("B wasn't deleted unread");
        assert_eq!(claimed_session(&next, &home), b);
        acknowledge_claude_binding(next);
        assert!(claim_claude_binding(&data, instance_id).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_record_whose_handling_failed_is_claimed_again_before_a_newer_one() {
        let root = temp_dir();
        let data = root.join("data");
        let home = root.join("home");
        let cwd = root.join("project");
        let instance_id = Uuid::new_v4();
        let a = Uuid::new_v4().to_string();
        let b = Uuid::new_v4().to_string();

        resume_hook(&data, &home, &cwd, instance_id, &a);
        let claimed = claim_claude_binding(&data, instance_id).unwrap();
        // Saving the binding failed, so the record isn't acknowledged; the
        // hook runs again before the next tick.
        drop(claimed);
        resume_hook(&data, &home, &cwd, instance_id, &b);

        let retry = claim_claude_binding(&data, instance_id).unwrap();
        assert_eq!(claimed_session(&retry, &home), a);
        acknowledge_claude_binding(retry);
        let next = claim_claude_binding(&data, instance_id).unwrap();
        assert_eq!(claimed_session(&next, &home), b);
        acknowledge_claude_binding(next);
        assert!(claim_claude_binding(&data, instance_id).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_non_resume_events_and_mismatched_transcript_names() {
        let root = temp_dir();
        let instance_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        for event in [
            json!({
                "session_id": session_id,
                "transcript_path": root.join(format!("{session_id}.jsonl")),
                "cwd": root,
                "hook_event_name": "SessionStart",
                "source": "compact"
            }),
            json!({
                "session_id": session_id,
                "transcript_path": root.join("other.jsonl"),
                "cwd": root,
                "hook_event_name": "SessionStart",
                "source": "resume"
            }),
        ] {
            assert!(
                write_claude_binding_from_reader(
                    &root,
                    instance_id,
                    std::io::Cursor::new(event.to_string()),
                )
                .is_err()
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    fn start_hook(data: &Path, pane: Uuid, source: &str, session_id: &str) {
        let event = json!({
            "session_id": session_id,
            "transcript_path": data.join(format!("{session_id}.jsonl")),
            "cwd": data,
            "hook_event_name": "SessionStart",
            "source": source
        });
        write_claude_binding_from_reader(data, pane, std::io::Cursor::new(event.to_string()))
            .unwrap();
    }

    /// Without the startup note, a Claude whose hooks are turned off looks just
    /// like one that never changed conversation.
    #[test]
    fn a_claude_that_has_only_started_is_confirmed_by_its_startup_note() {
        let data = temp_dir();
        let pane = Uuid::new_v4();
        let [a, b] = [(); 2].map(|()| Uuid::new_v4().to_string());
        let launched_at = SystemTime::now();
        let confirms = |id: &str, launched_at| {
            claude_hook_confirms(&data, pane, id, launched_at, None).unwrap()
        };
        assert!(!confirms(&a, launched_at), "the hook has said nothing");

        start_hook(&data, pane, "startup", &a);
        assert!(confirms(&a, launched_at));
        assert!(!confirms(&b, launched_at));
        let later = SystemTime::now() + Duration::from_secs(1);
        assert!(!confirms(&a, later), "an earlier launch's note");
        // It isn't a binding record, so discovery can't take it for a switch.
        assert!(claim_claude_binding(&data, pane).is_none());

        // `/clear`: from the hook's write on, A is unconfirmed, whatever muxel
        // has stored, and stays so while muxel holds the record.
        start_hook(&data, pane, "clear", &b);
        assert!(!confirms(&a, launched_at));
        assert!(!confirms(&b, launched_at), "muxel hasn't taken it yet");
        let record = claim_claude_binding(&data, pane).unwrap();
        assert!(!confirms(&a, launched_at));
        acknowledge_claude_binding(record);
        std::fs::remove_dir_all(data).unwrap();
    }

    /// A missing record says that Claude hasn't changed conversation.
    #[test]
    fn a_record_is_there_at_every_moment_while_the_next_one_replaces_it() {
        let data = temp_dir();
        let pane = Uuid::new_v4();
        start_hook(&data, pane, "clear", &Uuid::new_v4().to_string());
        let path = claude_binding_path(&data, pane);
        let done = std::sync::atomic::AtomicBool::new(false);
        let missing = std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let mut missing = 0;
                while !done.load(std::sync::atomic::Ordering::Acquire) {
                    missing += u32::from(matches!(read_claude_record(&path), Ok(None)));
                }
                missing
            });
            // A reader that keeps the old record open doesn't stop the next.
            let mut held = std::fs::File::open(&path).unwrap();
            for _ in 0..200 {
                start_hook(&data, pane, "clear", &Uuid::new_v4().to_string());
            }
            done.store(true, std::sync::atomic::Ordering::Release);
            let mut first = String::new();
            held.read_to_string(&mut first).unwrap();
            assert!(first.ends_with('}'), "{first}");
            reader.join().unwrap()
        });
        assert_eq!(missing, 0, "reads that found no record");
        std::fs::remove_dir_all(data).unwrap();
    }

    /// Claude doesn't run the hook again, so a change it can't write is one muxel
    /// never hears of. An ordinary save gives up long before this one is let go.
    #[cfg(windows)]
    #[test]
    fn the_hook_waits_for_another_program_to_let_go_of_its_record() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ: u32 = 1;
        let data = temp_dir();
        let pane = Uuid::new_v4();
        let [a, b] = [(); 2].map(|()| Uuid::new_v4().to_string());
        start_hook(&data, pane, "clear", &a);
        let path = claude_binding_path(&data, pane);
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)
            .unwrap();
        std::thread::scope(|scope| {
            let hook = scope.spawn(|| start_hook(&data, pane, "clear", &b));
            let since = std::time::Instant::now();
            while !hook.is_finished() && since.elapsed() < Duration::from_millis(600) {
                std::thread::yield_now();
            }
            drop(held);
            hook.join().unwrap();
        });
        let event: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(event["session_id"], b.as_str());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn only_a_record_written_later_is_newer() {
        let data = temp_dir();
        let pane = Uuid::new_v4();
        let path = claude_binding_path(&data, pane);
        let before = SystemTime::now() - Duration::from_secs(1);
        assert!(!claude_record_is_newer(&path, before), "there is none");
        start_hook(&data, pane, "clear", &Uuid::new_v4().to_string());
        assert!(claude_record_is_newer(&path, before));
        let after = SystemTime::now() + Duration::from_secs(1);
        assert!(!claude_record_is_newer(&path, after));
        // The same while muxel holds it.
        let record = claim_claude_binding(&data, pane).unwrap();
        assert!(!claude_record_is_newer(&path, before));
        let claimed = claude_claimed_binding_path(&data, pane);
        assert!(claude_record_is_newer(&claimed, before));
        acknowledge_claude_binding(record);
        // Half-written, or by a hook from before the stamp.
        for unstamped in ["{", "{}"] {
            std::fs::write(&path, unstamped).unwrap();
            assert!(!claude_record_is_newer(&path, before), "{unstamped}");
        }
        std::fs::remove_dir_all(data).unwrap();
    }

    /// Two hooks can wait at once, and the one of the later change get there first.
    #[cfg(windows)]
    #[test]
    fn a_hook_that_waited_leaves_a_later_ones_record_alone() {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Enough to write into the file, not to replace it.
        const FILE_SHARE_READ_WRITE: u32 = 3;
        let data = temp_dir();
        let pane = Uuid::new_v4();
        let [a, b, c] = [(); 3].map(|()| Uuid::new_v4().to_string());
        start_hook(&data, pane, "clear", &a);
        let path = claude_binding_path(&data, pane);
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(&path)
            .unwrap();
        std::thread::scope(|scope| {
            let hook = scope.spawn(|| start_hook(&data, pane, "clear", &b));
            let since = std::time::Instant::now();
            while !hook.is_finished() && since.elapsed() < Duration::from_millis(300) {
                std::thread::yield_now();
            }
            assert!(!hook.is_finished(), "it didn't wait");
            let mut later: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            later["session_id"] = json!(c);
            stamp_claude_event(&mut later, Uuid::new_v4(), SystemTime::now());
            std::fs::write(&path, later.to_string()).unwrap();
            hook.join().unwrap();
        });
        drop(held);
        let event: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(event["session_id"], c.as_str());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn a_handled_record_confirms_its_conversation_until_the_next_one() {
        let data = temp_dir();
        let pane = Uuid::new_v4();
        let [a, b] = [(); 2].map(|()| Uuid::new_v4().to_string());
        let launched_at = SystemTime::now();
        start_hook(&data, pane, "resume", &a);
        let record = claim_claude_binding(&data, pane).unwrap();
        let handled = HandledClaudeRecord {
            identity: record.identity(),
            session_id: a.clone(),
            recorded_at: Some(SystemTime::now()),
        };
        let confirms =
            || claude_hook_confirms(&data, pane, &a, launched_at, Some(&handled)).unwrap();
        // The claimed file outlives its handling when deleting it fails.
        assert!(confirms());
        // Whatever conversation the pane has stored since, the record named A.
        assert!(!claude_hook_confirms(&data, pane, &b, launched_at, Some(&handled)).unwrap());
        // A newer record waits behind the claimed one, then alone.
        start_hook(&data, pane, "clear", &b);
        assert!(!confirms());
        acknowledge_claude_binding(record);
        assert!(!confirms());
        acknowledge_claude_binding(claim_claude_binding(&data, pane).unwrap());
        assert!(confirms());

        // A record that can't be read may name another conversation.
        std::fs::create_dir(claude_binding_path(&data, pane)).unwrap();
        assert!(claude_hook_confirms(&data, pane, &a, launched_at, Some(&handled)).is_err());
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn rejects_transcript_paths_that_escape_or_nest_below_the_project_store() {
        let root = temp_dir();
        let data = root.join("data");
        let home = root.join("home");
        let projects = home.join(".claude/projects");
        std::fs::create_dir_all(&projects).unwrap();
        let instance_id = Uuid::new_v4();
        let session_id = Uuid::new_v4().to_string();
        let cwd = root.join("project");

        let outside = home.join(".claude").join(format!("{session_id}.jsonl"));
        std::fs::write(&outside, "{}\n").unwrap();
        let traversal = projects.join("..").join(format!("{session_id}.jsonl"));

        let nested = projects
            .join("project")
            .join("nested")
            .join(format!("{session_id}.jsonl"));
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "{}\n").unwrap();

        for transcript in [traversal, nested] {
            let event = json!({
                "session_id": session_id,
                "transcript_path": transcript,
                "cwd": cwd,
                "hook_event_name": "SessionStart",
                "source": "resume"
            });
            write_claude_binding_from_reader(
                &data,
                instance_id,
                std::io::Cursor::new(event.to_string()),
            )
            .unwrap();
            assert_eq!(
                read_claude_binding(&data, instance_id, &home).map(|binding| binding.session_id),
                None
            );
        }

        #[cfg(unix)]
        {
            let escaped = root.join("escaped-project");
            std::fs::create_dir_all(&escaped).unwrap();
            std::fs::write(escaped.join(format!("{session_id}.jsonl")), "{}\n").unwrap();
            let linked = projects.join("linked-project");
            std::os::unix::fs::symlink(&escaped, &linked).unwrap();
            let event = json!({
                "session_id": session_id,
                "transcript_path": linked.join(format!("{session_id}.jsonl")),
                "cwd": cwd,
                "hook_event_name": "SessionStart",
                "source": "resume"
            });
            write_claude_binding_from_reader(
                &data,
                instance_id,
                std::io::Cursor::new(event.to_string()),
            )
            .unwrap();
            assert_eq!(
                read_claude_binding(&data, instance_id, &home).map(|binding| binding.session_id),
                None
            );
        }

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_pane_muxel_starts_itself_is_told_its_own_instance_id_and_no_other_carries_one() {
        let pair = |k: &str, v: &str| (k.to_string(), v.to_string());
        let id = Uuid::new_v4();
        let configured = vec![
            pair("FOO", "bar"),
            pair("muxel_instance_id", "stale"),
            pair(MUXEL_INSTANCE_ID_ENV, "also-stale"),
        ];

        let (local, removed) = pane_env(&configured, Vec::new(), id, PaneProcess::Program, false);
        assert_eq!(
            local,
            vec![
                pair("FOO", "bar"),
                pair(MUXEL_INSTANCE_ID_ENV, &id.to_string())
            ]
        );
        assert!(removed.is_empty());
        // It is what the Claude hook reads back.
        assert_eq!(
            hook_instance_from_args(
                [OsString::from(CLAUDE_HOOK_FLAG)],
                Some(local[1].1.clone().into())
            ),
            Ok(Some(id))
        );

        // A tmux client has no id, set or inherited (tmux hands the id over).
        let (client, removed) =
            pane_env(&configured, Vec::new(), id, PaneProcess::TmuxClient, false);
        assert_eq!(client, vec![pair("FOO", "bar")]);
        assert_eq!(removed, [MUXEL_INSTANCE_ID_ENV]);

        // Nor has an ssh client, which an ssh `SendEnv` could forward it from. What
        // the launch needs, such as ssh's password, is kept.
        let launch = vec![pair("SSHPASS", "pw")];
        let (remote, removed) = pane_env(&configured, launch, id, PaneProcess::SshClient, false);
        assert_eq!(remote, vec![pair("FOO", "bar"), pair("SSHPASS", "pw")]);
        assert_eq!(removed, [MUXEL_INSTANCE_ID_ENV]);
    }

    #[test]
    fn a_tmux_panes_program_gets_its_own_id_or_none_never_the_servers() {
        let id = Uuid::new_v4();
        let own = format!("{MUXEL_INSTANCE_ID_ENV}={id}");
        let clear = [
            "set-environment",
            "-g",
            "-u",
            MUXEL_INSTANCE_ID_ENV,
            ";",
            "set-environment",
            "-g",
            "-u",
            muxel_core::control::TASK_LAUNCH_TOKEN_ENV,
            ";",
            "set-environment",
            "-g",
            "-u",
            muxel_core::child_env::CLAUDE_JOB_DIR_ENV,
            ";",
        ];
        // After `-u set -g mouse on ;`, before the session is created.
        let args = tmux_pane_args(
            Socket::Default,
            "s",
            Some(("claude", &[])),
            id,
            true,
            None,
            None,
        )
        .unwrap()
        .args;
        let new = args.iter().position(|arg| arg == "new-session").unwrap();
        assert_eq!(args[new - clear.len()..new], clear);
        assert_eq!(
            args[new..],
            [
                "new-session",
                "-A",
                "-s",
                "s",
                "-e",
                &own,
                "--",
                "sh",
                "-c",
                "tmux set-option -t \"$TMUX_PANE\" @muxel_control_pane \"$TMUX_PANE\" 2>/dev/null; exec \"${SHELL:-/bin/sh}\" -c \"$1\"",
                "muxel-agent",
                "claude"
            ]
        );
        // Older tmux has no `-e`: the program starts without an id rather than
        // with whichever pane's the server had.
        let args = tmux_pane_args(Socket::Default, "s", None, id, false, None, None)
            .unwrap()
            .args;
        let new = args.iter().position(|arg| arg == "new-session").unwrap();
        assert_eq!(args[new - clear.len()..new], clear);
        assert_eq!(args[new..], ["new-session", "-A", "-s", "s"]);
    }

    /// muxel's own server is named ahead of everything else the client is told; a
    /// pane from before it had one reattaches on the default server with exactly
    /// the argv it always had.
    #[test]
    fn a_tmux_pane_names_the_server_its_session_is_on() {
        let id = Uuid::new_v4();
        let private = tmux_pane_args(
            Socket::Private,
            "s",
            Some(("claude", &[])),
            id,
            true,
            None,
            None,
        )
        .unwrap()
        .args;
        let default = tmux_pane_args(
            Socket::Default,
            "s",
            Some(("claude", &[])),
            id,
            true,
            None,
            None,
        )
        .unwrap()
        .args;
        assert_eq!(private[..2], ["-L", "mxl"]);
        assert_eq!(private[2..], default[..]);
        assert_eq!(default[0], "-u");
    }

    #[test]
    fn isolated_tmux_sets_profile_only_on_its_session_and_client() {
        let id = Uuid::new_v4();
        let root = Path::new("/isolated root/quote'and;equals=dir");
        let argv = vec!["two words".into(), "".into(), "--flag".into()];
        let launch = tmux_pane_args(
            Socket::Default,
            "s",
            Some(("agent", &argv)),
            id,
            true,
            Some(root),
            None,
        )
        .unwrap();
        assert_eq!(&launch.args[..2], Socket::isolated(root).args());
        let new = launch
            .args
            .iter()
            .position(|arg| arg == "new-session")
            .unwrap();
        assert_eq!(&launch.args[new..new + 4], ["new-session", "-A", "-s", "s"]);
        for (i, (key, value)) in launch.env.iter().enumerate() {
            assert_eq!(launch.args[new + 4 + i * 2], "-e");
            assert_eq!(launch.args[new + 5 + i * 2], format!("{key}={value}"));
        }
        assert_eq!(launch.env.len(), 3);
        assert_eq!(
            &launch.args[new + 10..],
            [
                "--",
                "sh",
                "-c",
                "tmux set-option -t \"$TMUX_PANE\" @muxel_control_pane \"$TMUX_PANE\" 2>/dev/null; exec \"$@\"",
                "muxel-agent",
                "agent",
                "two words",
                "",
                "--flag"
            ]
        );
        // No profile values are installed globally on this profile's server.
        assert_eq!(
            launch.args[2..8]
                .iter()
                .chain(launch.args[new - 15..new].iter())
                .map(String::as_str)
                .collect::<Vec<_>>(),
            [
                "-u",
                "set",
                "-g",
                "mouse",
                "on",
                ";",
                "set-environment",
                "-g",
                "-u",
                MUXEL_INSTANCE_ID_ENV,
                ";",
                "set-environment",
                "-g",
                "-u",
                muxel_core::control::TASK_LAUNCH_TOKEN_ENV,
                ";",
                "set-environment",
                "-g",
                "-u",
                muxel_core::child_env::CLAUDE_JOB_DIR_ENV,
                ";"
            ]
        );
        let configured = vec![
            ("MUXEL_CONTROL".into(), "foreign.json".into()),
            ("muxel_control".into(), "also-foreign.json".into()),
            ("muxel_user_data_dir".into(), "".into()),
        ];
        let (client, removed) =
            pane_env(&configured, launch.env, id, PaneProcess::TmuxClient, true);
        assert_eq!(removed, [MUXEL_INSTANCE_ID_ENV]);
        assert!(!client.iter().any(|(key, _)| key == MUXEL_INSTANCE_ID_ENV));
        for key in [muxel_store::USER_DATA_DIR_ENV, crate::control::CONTROL_ENV] {
            assert_eq!(
                client
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case(key))
                    .count(),
                1
            );
        }
        assert_eq!(
            client.last().unwrap(),
            &(
                "MUXEL_CONTROL".into(),
                root.join("data")
                    .join(muxel_core::control::ENDPOINT_FILE)
                    .to_str()
                    .unwrap()
                    .into()
            )
        );
        assert!(tmux_pane_args(Socket::Default, "s", None, id, false, Some(root), None).is_err());
    }

    #[test]
    fn task_launch_credential_is_fresh_and_only_its_hash_survives_a_save() {
        use muxel_core::Workspace;
        use muxel_terminal::CommandSpec;

        let pane = Uuid::new_v4();
        let task = Uuid::new_v4();
        let mut workspace = Workspace::default();
        workspace.task_links.insert(pane, task);
        let mut spec = CommandSpec::program("fake-agent", vec!["--fixture".into()]);
        let first = prepare_task_launch(&mut spec, true, PaneProcess::Program)
            .unwrap()
            .unwrap();
        let token = spec.task_launch_token.as_ref().unwrap();
        assert_eq!(token.0.len(), 64);
        assert!(!format!("{spec:?}").contains(&token.0));
        assert!(workspace.set_task_launch_hash(pane, Some(first)));
        let root = temp_dir();
        let path = root.join("workspace.json");
        muxel_store::save_workspace_to(&path, &workspace).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        let mut restored = muxel_store::load_workspace_from(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(&root).unwrap();
        assert!(!saved.contains(&token.0));
        assert!(saved.contains("task_launch_hashes"));
        assert_eq!(
            restored.authenticated_task_link(pane, Some(&first)),
            Some(task)
        );

        let fresh = prepare_task_launch(&mut spec, true, PaneProcess::Program)
            .unwrap()
            .unwrap();
        assert_ne!(first, fresh);
        assert!(restored.set_task_launch_hash(pane, Some(fresh)));
        assert_eq!(restored.authenticated_task_link(pane, Some(&first)), None);
        assert_eq!(
            restored.authenticated_task_link(pane, Some(&fresh)),
            Some(task)
        );
        assert!(restored.retain_task_links(|_, _| false));
        assert!(restored.task_launch_hashes.is_empty());
    }

    #[test]
    fn task_launch_keeps_the_proof_out_of_tmux_client_argv_and_ssh() {
        use muxel_terminal::CommandSpec;

        let id = Uuid::new_v4();
        let public_id = format!("{id}.1");
        let program = "/fixture with space/muxel";
        let launch = tmux_pane_args(
            Socket::Private,
            "task",
            Some(("fake-agent", &["fixture argument".into()])),
            id,
            true,
            None,
            Some((program, &public_id)),
        )
        .unwrap();
        let mut tmux = CommandSpec::program("tmux", launch.args);
        assert!(
            prepare_task_launch(&mut tmux, true, PaneProcess::TmuxClient)
                .unwrap()
                .is_none()
        );
        assert!(tmux.task_launch_token.is_none());
        // Both fresh and reattached panes use this command. The reserved key
        // appears only in the clear operation checked above.
        let key = muxel_core::control::TASK_LAUNCH_TOKEN_ENV;
        assert!(
            !tmux
                .args
                .iter()
                .any(|arg| arg.starts_with(&format!("{key}=")))
        );
        assert!(launch.env.iter().all(|(name, _)| name != key));
        assert!(
            tmux.args
                .windows(2)
                .any(|args| args == ["new-session", "-A"])
        );
        assert!(
            tmux.args
                .windows(2)
                .any(|args| args == [program, public_id.as_str()])
        );
        assert!(
            tmux.args
                .iter()
                .any(|arg| arg.contains(muxel_core::control::TMUX_TASK_LAUNCH_FLAG))
        );

        let mut ssh = CommandSpec::program("ssh", vec![]);
        assert!(
            prepare_task_launch(&mut ssh, true, PaneProcess::SshClient)
                .unwrap()
                .is_none()
        );
        assert!(ssh.task_launch_token.is_none());
        let mut unlinked = CommandSpec::shell();
        assert!(
            prepare_task_launch(&mut unlinked, false, PaneProcess::Program)
                .unwrap()
                .is_none()
        );
        assert!(unlinked.task_launch_token.is_none());
    }

    #[test]
    fn isolated_tmux_client_keeps_the_root_while_argv_escapes_its_separator() {
        let root = Path::new("/isolated;");
        let launch = tmux_pane_args(
            Socket::Default,
            "s",
            None,
            Uuid::new_v4(),
            true,
            Some(root),
            None,
        )
        .unwrap();
        assert!(
            launch
                .args
                .contains(&r"MUXEL_USER_DATA_DIR=/isolated\;".to_string())
        );
        assert!(
            launch
                .env
                .contains(&("MUXEL_USER_DATA_DIR".into(), "/isolated;".into()))
        );
        let endpoint = root.join("data").join(muxel_core::control::ENDPOINT_FILE);
        assert!(
            launch
                .args
                .contains(&format!("MUXEL_CONTROL={}", endpoint.display()))
        );
    }

    #[test]
    fn profile_overrides_remain_configurable_without_isolation() {
        let id = Uuid::new_v4();
        let configured = vec![
            ("muxel_user_data_dir".into(), "configured-root".into()),
            ("MUXEL_CONTROL".into(), "configured-control".into()),
            ("FOO".into(), "bar".into()),
        ];
        for process in [
            PaneProcess::Program,
            PaneProcess::TmuxClient,
            PaneProcess::SshClient,
        ] {
            let (env, removed) = pane_env(&configured, vec![], id, process, false);
            assert_eq!(&env[..configured.len()], &configured);
            assert!(!removed.iter().any(|key| key == crate::control::CONTROL_ENV));
        }
        for process in [PaneProcess::Program, PaneProcess::SshClient] {
            let (env, removed) = pane_env(
                &configured,
                vec![("muxel_control".into(), "untrusted-launch".into())],
                id,
                process,
                true,
            );
            assert!(!env.iter().any(|(key, _)| {
                key.eq_ignore_ascii_case(muxel_store::USER_DATA_DIR_ENV)
                    || key.eq_ignore_ascii_case(crate::control::CONTROL_ENV)
            }));
            assert!(env.contains(&("FOO".into(), "bar".into())));
            assert!(removed.contains(&crate::control::CONTROL_ENV.to_string()));
            assert_eq!(
                removed.contains(&MUXEL_INSTANCE_ID_ENV.to_string()),
                process == PaneProcess::SshClient
            );
        }
    }

    #[test]
    fn isolated_direct_preset_overrides_cannot_escape_in_spawned_pty_children() {
        let root = temp_dir();
        for value in ["", "foreign-profile"] {
            for lowercase in [false, true] {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "session_binding::tests::isolated_direct_child_probe",
                        "--nocapture",
                    ])
                    .env("MUXEL_B3_PROBE_STAGE", "launch")
                    .env("MUXEL_B3_PROBE_ROOT", &root)
                    .env("MUXEL_B3_PRESET_VALUE", value)
                    .env("MUXEL_B3_LOWERCASE", lowercase.to_string())
                    .env(muxel_store::USER_DATA_DIR_ENV, &root)
                    .env(crate::control::CONTROL_ENV, "inherited-foreign.json")
                    .env(MUXEL_INSTANCE_ID_ENV, "inherited-wrong-id")
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "value={value:?}, lowercase={lowercase}: {}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn isolated_direct_child_probe() {
        let Ok(stage) = std::env::var("MUXEL_B3_PROBE_STAGE") else {
            return;
        };
        let root = std::env::var_os("MUXEL_B3_PROBE_ROOT").unwrap();
        if stage == "observe" {
            assert_eq!(
                std::env::var_os(muxel_store::USER_DATA_DIR_ENV),
                Some(root.clone())
            );
            assert_eq!(
                muxel_store::data_dir(),
                Some(PathBuf::from(root).join("data"))
            );
            assert!(std::env::var_os(crate::control::CONTROL_ENV).is_none());
            assert_eq!(
                std::env::var(MUXEL_INSTANCE_ID_ENV).unwrap(),
                std::env::var("MUXEL_B3_EXPECTED_ID").unwrap()
            );
            println!("B3_ISOLATED_CHILD_OK");
            return;
        }
        let lowercase = std::env::var("MUXEL_B3_LOWERCASE").unwrap() == "true";
        let value = std::env::var("MUXEL_B3_PRESET_VALUE").unwrap();
        let keys = [muxel_store::USER_DATA_DIR_ENV, crate::control::CONTROL_ENV];
        let configured: Vec<_> = keys
            .into_iter()
            .map(|key| {
                (
                    if lowercase {
                        key.to_ascii_lowercase()
                    } else {
                        key.to_string()
                    },
                    value.clone(),
                )
            })
            .collect();
        let id = Uuid::new_v4();
        let (env, env_remove) = pane_env(&configured, Vec::new(), id, PaneProcess::Program, true);
        let mut spec = muxel_terminal::CommandSpec::program(
            std::env::current_exe().unwrap().to_str().unwrap(),
            vec![
                "--exact".into(),
                "session_binding::tests::isolated_direct_child_probe".into(),
                "--nocapture".into(),
            ],
        );
        spec.env = env;
        spec.env.extend([
            ("MUXEL_B3_PROBE_STAGE".into(), "observe".into()),
            ("MUXEL_B3_EXPECTED_ID".into(), id.to_string()),
        ]);
        spec.env_remove = env_remove;
        let (_session, rx) = muxel_terminal::TerminalSession::spawn(spec, 100, 30).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut output = Vec::new();
        loop {
            assert!(
                std::time::Instant::now() < deadline,
                "child timed out: {}",
                String::from_utf8_lossy(&output)
            );
            match rx.try_recv() {
                Ok(muxel_terminal::PtyChunk::Output(bytes)) => output.extend(bytes),
                Ok(muxel_terminal::PtyChunk::Exit {
                    code, read_error, ..
                }) => {
                    assert_eq!(code, Some(0), "{}", String::from_utf8_lossy(&output));
                    assert!(read_error.is_none());
                    assert!(String::from_utf8_lossy(&output).contains("B3_ISOLATED_CHILD_OK"));
                    break;
                }
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
            }
        }
    }

    #[test]
    fn hook_mode_requires_one_valid_instance_uuid() {
        let id = Uuid::new_v4();
        assert_eq!(
            hook_instance_from_args(
                [OsString::from(CLAUDE_HOOK_FLAG), id.to_string().into()],
                None
            ),
            Ok(Some(id))
        );
        assert_eq!(
            hook_instance_from_args(
                [OsString::from(CLAUDE_HOOK_FLAG)],
                Some(id.to_string().into())
            ),
            Ok(Some(id))
        );
        assert!(hook_instance_from_args([OsString::from(CLAUDE_HOOK_FLAG)], None).is_err());
        assert_eq!(
            hook_instance_from_args([OsString::from("--other")], Some(id.to_string().into())),
            Ok(None)
        );
    }
}
