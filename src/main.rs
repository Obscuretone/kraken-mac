#![recursion_limit = "256"]

mod tabs_store;
mod window;

use kraken::{
    claude_store, cloud, engine, git_view, handoff, projects, quota, schedules, shell_highlight,
    transcript, workspace_file,
};

use engine::{ClaudeSetup, Engine, Event};
use projects::{ProjectBook, RemoteProject};
use kraken::owner_link::Link;
use std::os::unix::{ffi::OsStrExt, fs::DirBuilderExt};
use std::{env, fs, io};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Per-workspace viewer settings for a remote workspace, keyed by its full target.
pub(crate) fn remote_settings_path(project: &RemoteProject) -> Option<PathBuf> {
    use sha2::{Digest, Sha256};
    let support = PathBuf::from(env::var_os("HOME")?).join("Library/Application Support").join(app_name());
    let mut key = Sha256::new();
    key.update(project.installation_id.as_bytes());
    key.update([0]);
    key.update(project.workspace.as_os_str().as_bytes());
    Some(support.join("links").join(format!("{:x}.json", key.finalize())))
}

pub(crate) fn lock_remote_viewer(settings: &Path) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = settings.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let lock = fs::OpenOptions::new().write(true).create(true).truncate(false)
        .mode(0o600).open(settings.with_extension("viewer.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == -1 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::WouldBlock {
            Err(io::Error::other("This remote workspace is already open in a Kraken window."))
        } else { Err(error) };
    }
    Ok(lock)
}

/// The app's name from its bundle, normally "Kraken Alpha". State, settings and
/// window titles follow it. Unbundled runs use "Kraken Alpha".
pub fn app_name() -> &'static str {
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    NAME.get_or_init(|| {
        let bundle = objc2_foundation::NSBundle::mainBundle();
        bundle
            .objectForInfoDictionaryKey(&objc2_foundation::NSString::from_str("CFBundleName"))
            .and_then(|name| name.downcast::<objc2_foundation::NSString>().ok())
            .map(|name| name.to_string())
            .filter(|name| !name.trim().is_empty() && !name.contains('/'))
            .unwrap_or_else(|| "Kraken Alpha".into())
    })
}

fn local_projects_file() -> Option<PathBuf> {
    Some(PathBuf::from(env::var_os("HOME")?)
        .join("Library/Application Support")
        .join(app_name())
        .join("projects.json"))
}

fn local_chat_handoff_socket(projects: &Path) -> PathBuf {
    use sha2::{Digest, Sha256};
    let name = format!("{:x}", Sha256::digest(projects.as_os_str().as_bytes()));
    Path::new("/private/tmp")
        .join(format!("kraken-takeover-{}", unsafe { libc::getuid() }))
        .join(format!("{}.sock", &name[..24]))
}

fn bind_local_chat_handoff(projects: PathBuf, engine: &Engine) -> io::Result<kraken::desktop_bridge::DesktopBridge> {
    let path = local_chat_handoff_socket(&projects);
    let parent = path.parent().expect("local chat handoff socket directory");
    match fs::DirBuilder::new().mode(0o700).create(parent) {
        Ok(()) => (),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
        Err(error) => return Err(error),
    }
    kraken::desktop_bridge::DesktopBridge::bind_for_local_chat_handoff(&path, projects, engine.remote_sender())
}

/// One desktop Kraken per user. A second one would start its own Codex App
/// Server and fight the first over thread writer locks. Holds the lock for the
/// process lifetime; when it is taken, returns the running instance's PID.
fn claim_instance(dir: &Path) -> io::Result<Result<fs::File, Option<libc::pid_t>>> {
    use std::io::{Read, Seek, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    fs::create_dir_all(dir)?;
    let mut lock = fs::OpenOptions::new()
        .read(true).write(true).create(true).truncate(false).mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("instance.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EWOULDBLOCK) {
            return Err(error);
        }
        let mut pid = String::new();
        let _ = lock.read_to_string(&mut pid);
        return Ok(Err(pid.trim().parse().ok()));
    }
    lock.set_len(0)?;
    lock.rewind()?;
    write!(lock, "{}", std::process::id())?;
    Ok(Ok(lock))
}

fn main() {
    if env::args_os().nth(1).is_some_and(|argument| argument == "--build-revision") {
        println!("{}", option_env!("KRAKEN_BUNDLE_REVISION").unwrap_or("unrecorded"));
        return;
    }
    adopt_login_path();
    let result = run();
    kraken::communication_log::flush();
    if let Err(error) = result {
        eprintln!("Kraken: {error}");
        if env::args_os().nth(1).is_some_and(|argument| argument == "--remote-window") {
            window::show_remote_start_error(&error.to_string());
        }
        std::process::exit(1);
    }
}

/// Apps opened from the Dock or Finder get launchd's minimal `PATH`
/// (`/usr/bin:/bin:/usr/sbin:/sbin`). Homebrew's `codex` is a Node script, so
/// it then fails with "env: node: No such file or directory", and the tools
/// Codex and Claude run would be missing too. When `PATH` lacks the usual
/// install folders, take it from the login shell, falling back to a list of
/// standard folders. Runs before any thread starts.
fn adopt_login_path() {
    let current = env::var("PATH").unwrap_or_default();
    let has = |folder: &str| current.split(':').any(|entry| entry == folder);
    if has("/opt/homebrew/bin") || has("/usr/local/bin") {
        return;
    }
    let path = login_shell_path().unwrap_or_else(|| {
        let home = env::var("HOME").unwrap_or_default();
        let mut folders: Vec<String> = [
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
            "/usr/local/bin",
        ]
        .map(String::from)
        .into_iter()
        .chain([format!("{home}/.local/bin"), format!("{home}/.cargo/bin")])
        .collect();
        folders.extend(current.split(':').filter(|entry| !entry.is_empty()).map(String::from));
        folders.join(":")
    });
    // SAFETY: called first in main, before any other thread exists.
    unsafe { env::set_var("PATH", path) };
}

/// The `PATH` an interactive login shell would have, or `None` if the shell
/// fails, prints nothing usable, or takes longer than a few seconds.
fn login_shell_path() -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    const MARK: &str = "__KRAKEN_PATH__";
    let shell = env::var("SHELL").ok().filter(|shell| shell.starts_with('/'));
    let mut child = Command::new(shell.as_deref().unwrap_or("/bin/zsh"))
        .args(["-l", "-i", "-c", &format!("printf '{MARK}%s{MARK}' \"$PATH\"")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut output = String::new();
    child.stdout.take()?.take(64 * 1024).read_to_string(&mut output).ok()?;
    let path = output.split(MARK).nth(1)?.trim();
    (path.contains('/') && !path.contains('\n')).then(|| path.to_owned())
}

fn run() -> io::Result<()> {
    let mut binary = ["/opt/homebrew/bin/codex", "/usr/local/bin/codex"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file());
    let mut workspace = env::current_dir()?;
    if workspace.parent().is_none() {
        if let Some(home) = env::var_os("HOME") {
            workspace = PathBuf::from(home);
        }
    }
    let mut claude = kraken::providers::find_claude();
    let mut workspace_explicit = false;
    let mut project_settings = None;
    let mut owner_socket = None;
    let mut remote_host = None;
    let mut owner_config = None;
    let mut copied_workspace = false;
    let mut sync_configuration = false;
    let mut local_workspace = None;
    let mut doctor = false;
    let mut snapshot = None;
    let mut resume = Vec::new();
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--remote-window") => {}
            Some("--codex") => {
                binary = Some(PathBuf::from(args.next().ok_or_else(|| {
                    io::Error::other("--codex requires an absolute executable path")
                })?))
            }
            Some("--workspace") => {
                workspace = PathBuf::from(
                    args.next()
                        .ok_or_else(|| io::Error::other("--workspace requires a folder"))?,
                );
                workspace_explicit = true;
            }
            Some("--state") => {
                project_settings =
                    Some(PathBuf::from(args.next().ok_or_else(|| {
                        io::Error::other("--state requires a project settings file")
                    })?))
            }
            Some("--owner-socket") => {
                owner_socket = Some(PathBuf::from(args.next()
                    .ok_or_else(|| io::Error::other("--owner-socket requires an absolute socket path"))?));
            }
            Some("--remote-host") => {
                remote_host = Some(args.next().and_then(|host| host.into_string().ok())
                    .ok_or_else(|| io::Error::other("--remote-host requires an installation name"))?);
            }
            Some("--owner-link") => {
                owner_config = Some(PathBuf::from(args.next()
                    .ok_or_else(|| io::Error::other("--owner-link requires a pairing file"))?));
            }
            Some("--copied-workspace") => copied_workspace = true,
            Some("--sync-configuration") => sync_configuration = true,
            Some("--local-workspace") => local_workspace = Some(PathBuf::from(args.next()
                .ok_or_else(|| io::Error::other("--local-workspace requires a directory"))?)),
            Some("--claude") => {
                claude = Some(PathBuf::from(args.next().ok_or_else(|| {
                    io::Error::other("--claude requires an absolute executable path")
                })?))
            }
            Some("--no-claude") => claude = None,
            Some("--doctor") => doctor = true,
            Some("--snapshot") => {
                snapshot = Some(PathBuf::from(args.next().ok_or_else(|| {
                    io::Error::other("--snapshot requires a PNG output path")
                })?))
            }
            Some("--resume") => resume.push(
                args.next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(|| io::Error::other("--resume requires a thread ID"))?,
            ),
            Some("--help" | "-h") => {
                println!(
                    "Kraken [--workspace FOLDER] [--state PROJECTS_JSON] [--owner-socket ABSOLUTE_SOCKET | --codex ABSOLUTE_BINARY] [--claude ABSOLUTE_BINARY | --no-claude] [--resume THREAD_ID ...] [--snapshot FILE | --doctor]"
                );
                println!("Kraken --owner-link PAIRING_JSON --workspace REMOTE_FOLDER [--remote-host NAME]");
                println!("Kraken --sync-configuration --owner-link PAIRING_JSON --workspace REMOTE_FOLDER [--local-workspace LOCAL_FOLDER]");
                return Ok(());
            }
            _ => return Err(io::Error::other("Unknown argument. Run with --help.")),
        }
    }
    if let Some(config) = owner_config {
        if !workspace_explicit || doctor || owner_socket.is_some() {
            return Err(io::Error::other("A Protobuf connection requires --workspace with --owner-link."));
        }
        let config = config.canonicalize()?;
        let copied = copied_workspace.then_some(workspace.as_path());
        // Pairing is separate from sharing local configuration and account access.
        let link = Link::connect(&config, copied)?;
        if sync_configuration {
            let local = local_workspace.map(std::fs::canonicalize).transpose()?;
            let report = kraken::profile_sync::exchange(link.socket(), &workspace, local.as_deref())?;
            serde_json::to_writer_pretty(io::stdout().lock(), &report)?;
            println!();
            return Ok(());
        }
        let host = remote_host.unwrap_or_else(|| link.hostname().to_owned());
        let project = RemoteProject { host, workspace, config, installation_id: link.installation_id().to_owned(), copied: copied_workspace };
        project.validate()?;
        let settings = project_settings
            .or_else(|| snapshot.is_none().then(|| remote_settings_path(&project)).flatten());
        let _viewer_lock = settings.as_deref().map(lock_remote_viewer).transpose()?;
        let engine = Engine::attach_remote_owner(link.socket().to_owned(), project.workspace.clone())?;
        let projects = ProjectBook::open_remote(settings, project.workspace, project.host)?;
        window::run(engine, projects, resume, snapshot, Some(link));
        return Ok(());
    }
    if remote_host.is_some() || copied_workspace || sync_configuration || local_workspace.is_some() {
        return Err(io::Error::other("A remote workspace requires --owner-link."));
    }
    if let Some(socket) = owner_socket {
        if doctor || !socket.is_absolute() {
            return Err(io::Error::other("Owner attachment needs an absolute socket path and supports the viewer only."));
        }
        let workspace = workspace.canonicalize()?;
        let engine = Engine::attach_owner(socket.clone(), workspace.clone())?;
        let settings = project_settings.or_else(|| snapshot.is_none().then(|| socket.with_added_extension("viewer.json")));
        let projects = ProjectBook::open(settings, workspace, true)?;
        window::run(engine, projects, resume, snapshot, None);
        return Ok(());
    }
    let binary = binary
        .filter(|path| path.is_absolute() && path.is_file())
        .ok_or_else(|| {
            io::Error::other(
                "Install the official Codex CLI or supply its absolute path with --codex",
            )
        })?;
    let claude = match claude {
        Some(path) if !path.is_absolute() || !path.is_file() => {
            return Err(io::Error::other(
                "--claude needs the absolute path of the Claude Code executable",
            ));
        }
        found => found.map(|binary| ClaudeSetup {
            binary,
            config_dir: None,
        }),
    };
    let workspace = workspace.canonicalize()?;
    if !workspace.is_dir() || workspace.to_str().is_none() {
        return Err(io::Error::other(
            "Workspace must be a folder with a valid UTF-8 path",
        ));
    }
    if doctor {
        match &claude {
            None => println!("Claude Code not found (install it, or pass --claude)"),
            Some(setup) => match engine::claude_auth_status(setup) {
                Ok((true, method)) => println!("Claude Code signed in ({method})"),
                Ok((false, _)) => {
                    println!("Claude Code not signed in (run `claude auth login`)")
                }
                Err(error) => println!("Claude Code unavailable: {error}"),
            },
        }
        let engine = Engine::launch(binary, workspace)?;
        let deadline = Instant::now() + Duration::from_secs(17);
        let account = loop {
            match engine
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(Event::QuotaCleared) => {}
                result => break result,
            }
        };
        let result = match account {
            Ok(Event::Account { mode, pid }) => {
                println!("App Server ready (PID {pid})\nAccount mode: {mode}");
                if mode == "ChatGPT" && engine.send(engine::Action::ReadQuota).is_ok() {
                    match engine.events.recv_timeout(Duration::from_secs(17)) {
                        Ok(Event::Quota(quota)) => {
                            let windows = quota
                                .buckets()
                                .flat_map(|(_, bucket)| [bucket.primary, bucket.secondary])
                                .flatten()
                                .count();
                            println!("Codex quota ready ({windows} usage windows)");
                        }
                        _ => println!("Codex quota unavailable"),
                    }
                }
                Ok(())
            }
            Ok(Event::Failure(error)) => Err(io::Error::other(error)),
            Ok(Event::CodexDown(message)) => Err(io::Error::other(message)),
            _ => Err(io::Error::other("App Server handshake failed")),
        };
        engine.stop();
        return result;
    }
    let normal_state = project_settings.is_none();
    let mut _instance = None;
    if normal_state && snapshot.is_none()
        && let Some(home) = env::var_os("HOME").map(PathBuf::from)
    {
        let support = home.join("Library/Application Support");
        match claim_instance(&support.join(app_name()))? {
            Ok(lock) => _instance = Some(lock),
            Err(running) => {
                if let Some(app) = running.and_then(|pid| {
                    objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                }) {
                    app.activateWithOptions(objc2_app_kit::NSApplicationActivationOptions(0));
                }
                return Err(io::Error::other(format!("{} is already running.", app_name())));
            }
        }
    }
    let settings = project_settings.or_else(|| {
        snapshot.is_none().then(local_projects_file).flatten()
    });
    let replies = settings.as_ref().map(|path| path.with_extension("replies"));
    let claude_organization = settings.as_ref().map(|path| path.with_extension("claude-chats.json"));
    let mut projects = ProjectBook::open(settings.clone(), workspace, workspace_explicit)?;
    if normal_state && snapshot.is_none()
        && let Err(error) = projects.persist_current()
    {
        eprintln!("Kraken could not save the current project: {}", error.kind());
    }
    let engine = Engine::launch_with_project_catalog(
        binary,
        projects.current().to_owned(),
        claude,
        replies,
        claude_organization,
        settings.clone(),
    )?;
    let bridge_path = env::var_os("KRAKEN_DESKTOP_BRIDGE_SOCKET").map(PathBuf::from);
    let _chat_handoff = if normal_state && snapshot.is_none() {
        settings.clone().and_then(|projects| match bind_local_chat_handoff(projects, &engine) {
            Ok(handoff) => Some(handoff),
            Err(error) => {
                eprintln!("Kraken local chat handoff unavailable: {}", error.kind());
                None
            }
        })
    } else {
        None
    };
    let _bridge = if snapshot.is_none() {
        bridge_path.zip(settings).and_then(|(path, settings)| {
            match kraken::desktop_bridge::DesktopBridge::bind_for_project_catalog(
                &path, settings, engine.remote_sender(),
            ) {
                Ok(bridge) => Some(bridge),
                Err(error) => {
                    eprintln!("Kraken desktop bridge unavailable: {}", error.kind());
                    None
                }
            }
        })
    } else {
        None
    };
    let _writer_handoff = snapshot.is_none().then(|| {
        kraken::desktop_bridge::DesktopBridge::bind_writer_handoff(engine.remote_sender())
            .map_err(|error| eprintln!("Kraken writer handoff unavailable: {}", error.kind()))
            .ok()
    }).flatten();
    window::run(engine, projects, resume, snapshot, None);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> io::Result<Self> {
            let path = env::temp_dir().join(format!(
                "kraken-migration-{}",
                claude_store::new_session_id()?
            ));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn second_desktop_instance_finds_the_first() -> io::Result<()> {
        let scratch = Scratch::new()?;
        let first = claim_instance(&scratch.0)?.expect("first claim");
        let pid = std::process::id() as libc::pid_t;
        assert_eq!(claim_instance(&scratch.0)?.err(), Some(Some(pid)));
        drop(first);
        assert!(claim_instance(&scratch.0)?.is_ok());
        Ok(())
    }
}
