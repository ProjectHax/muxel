//! Keeps the panel running in one muxel window, for as long as [`Panel`] lives.

use crate::proto::State;
use crate::secrets;
use crate::serve::{Stop, Stopper, stopper};
use crate::window::{Assets, FromBrowser, Window};
use crate::{gate, host, ports};
use anyhow::Result;
use muxel_core::web::{ConfigProblem, WebConfig};
use muxel_store::web as files;
use parking_lot::Mutex;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;
use uuid::Uuid;

/// How soon a window notices new settings, or that the one with the port closed.
const LOOK_EVERY: Duration = Duration::from_secs(1);
/// How long to leave a port alone that something else has.
const RETRY_PORT: Duration = Duration::from_secs(5);

/// muxel's language and what it calls things in that, as JSON for the page: `lang`, and
/// `words` by their English.
pub type Words = Arc<dyn Fn() -> String + Send + Sync>;

/// The panel's part in this window. Dropping it closes every connection.
pub struct Panel {
    shared: Arc<PanelState>,
    runtime: Option<tokio::runtime::Runtime>,
    _stopper: Stopper,
}

struct PanelState {
    window: Arc<Window>,
    role: Mutex<Role>,
    app: async_channel::Sender<FromBrowser>,
    words: Words,
    look: Notify,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelStatus {
    pub role: Role,
    /// How many browsers have this window's workspace open.
    pub browsers: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Role {
    /// Turned off, or not started yet.
    Off,
    /// This window has the port.
    Listening(SocketAddr),
    /// Another window has it, and passes on what is for this one.
    Elsewhere,
    Problem(Problem),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    Config(ConfigProblem),
    /// Another program has the port.
    PortInUse(u16),
    /// A page of this computer was relayed there, and browsers may still have it.
    PortHadPages(u16),
    /// The address isn't one of this computer's.
    NoSuchAddress,
    Other(String),
}

impl Panel {
    /// Start for the window that has `workspace` open. What it does then follows
    /// the settings file, whichever window changes that.
    pub fn start(
        workspace: Uuid,
        assets: Assets,
        words: Words,
    ) -> Result<(Self, async_channel::Receiver<FromBrowser>)> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("muxel-web")
            .enable_all()
            .build()?;
        let (app, heard) = async_channel::bounded(1024);
        let shared = Arc::new(PanelState {
            window: Window::new(assets, app.clone()),
            role: Mutex::new(Role::Off),
            app,
            words,
            look: Notify::new(),
        });
        let (stopper, stop) = stopper();
        runtime.spawn(run(shared.clone(), workspace, stop));
        let panel = Self {
            shared,
            runtime: Some(runtime),
            _stopper: stopper,
        };
        Ok((panel, heard))
    }

    /// Look at the settings now, after changing them.
    pub fn settings_changed(&self) {
        self.shared.look.notify_one();
    }

    pub fn status(&self) -> PanelStatus {
        PanelStatus {
            role: self.shared.role.lock().clone(),
            browsers: self.browsers(),
        }
    }

    pub fn browsers(&self) -> usize {
        self.shared.window.browsers()
    }

    /// Show `state` to every browser, unless it is what they see already.
    pub fn publish(&self, state: State) {
        self.shared.window.board.publish(state);
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

impl PanelState {
    fn set_role(&self, role: Role) {
        let changed = std::mem::replace(&mut *self.role.lock(), role.clone()) != role;
        if changed {
            log::info!("web panel: {role:?}");
            let _ = self.app.try_send(FromBrowser::StatusChanged);
        }
    }
}

/// The settings, and whether there is a password: all that decides whether and
/// where to listen.
type Settings = Result<(WebConfig, bool), String>;

fn settings() -> Settings {
    let read = || anyhow::Ok((files::load_config()?, secrets::has_password()?));
    read().map_err(|error| format!("{error:#}"))
}

async fn run(shared: Arc<PanelState>, workspace: Uuid, mut stop: Stop) {
    tokio::select! {
        () = keep_open(&shared, workspace) => {}
        () = stop.stopped() => {}
    }
}

async fn keep_open(shared: &Arc<PanelState>, workspace: Uuid) {
    // While the panel is on, this window answers for its workspace.
    let mut window: Option<Stopper> = None;
    loop {
        let settings = settings();
        let on = matches!(&settings, Ok((config, _)) if config.enabled);
        if on && window.is_none() {
            let (stopper, stop) = stopper();
            // Before the port is open: a browser would find the workspace closed, and ask
            // for another window with it.
            if let Err(error) = shared.window.clone().listen(workspace, stop).await {
                shared.set_role(Role::Problem(Problem::Other(format!("{error:#}"))));
                tokio::time::sleep(RETRY_PORT).await;
                continue;
            }
            window = Some(stopper);
        } else if !on {
            window = None;
        }
        let wait = match &settings {
            Err(error) => {
                shared.set_role(Role::Problem(Problem::Other(error.clone())));
                LOOK_EVERY
            }
            Ok((config, _)) if !config.enabled => {
                shared.set_role(Role::Off);
                LOOK_EVERY
            }
            Ok((config, has_password)) => match config.listen_on(*has_password) {
                Err(problem) => {
                    shared.set_role(Role::Problem(Problem::Config(problem)));
                    LOOK_EVERY
                }
                Ok(address) => own_port(shared, config, address, &settings).await,
            },
        };
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = shared.look.notified() => {}
        }
    }
}

/// Serve the port while the settings stay as they are, if no other window does.
/// Returns how long to wait before looking again.
async fn own_port(
    shared: &Arc<PanelState>,
    config: &WebConfig,
    address: SocketAddr,
    settings_now: &Settings,
) -> Duration {
    let _lock = match files::try_own_port() {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            shared.set_role(Role::Elsewhere);
            return LOOK_EVERY;
        }
        Err(error) => {
            shared.set_role(Role::Problem(Problem::Other(format!("{error:#}"))));
            return RETRY_PORT;
        }
    };
    match ports::had_page(address.port()) {
        Ok(false) => {}
        Ok(true) => {
            shared.set_role(Role::Problem(Problem::PortHadPages(address.port())));
            return RETRY_PORT;
        }
        Err(error) => {
            shared.set_role(Role::Problem(Problem::Other(format!("{error:#}"))));
            return RETRY_PORT;
        }
    }
    let (_stopper, stop) = stopper();
    let gate = match gate::open(
        config.clone(),
        address,
        shared.app.clone(),
        shared.words.clone(),
        stop,
    )
    .await
    {
        Ok(gate) => gate,
        Err(error) => {
            shared.set_role(Role::Problem(why_not(&error, address.port())));
            return RETRY_PORT;
        }
    };
    if let Err(error) = ports::panel_is_at(address.port()) {
        shared.set_role(Role::Problem(Problem::Other(format!("{error:#}"))));
        return RETRY_PORT;
    }
    shared.set_role(Role::Listening(address));
    let changed = async {
        loop {
            tokio::select! {
                () = tokio::time::sleep(LOOK_EVERY) => {}
                () = shared.look.notified() => {}
            }
            if settings() != *settings_now {
                return;
            }
        }
    };
    tokio::select! {
        () = gate => {}
        () = changed => {}
    }
    Duration::ZERO
}

fn why_not(error: &anyhow::Error, port: u16) -> Problem {
    match error.downcast_ref::<std::io::Error>().map(|e| e.kind()) {
        Some(std::io::ErrorKind::AddrInUse) => Problem::PortInUse(port),
        Some(std::io::ErrorKind::AddrNotAvailable) => Problem::NoSuchAddress,
        _ => Problem::Other(format!("{error:#}")),
    }
}

/// Addresses to open the panel at, the most useful first.
pub fn urls(config: &WebConfig) -> Vec<String> {
    let Some(address) = config.address() else {
        return Vec::new();
    };
    let at = |host: String| format!("https://{host}:{}", config.port);
    if !address.is_unspecified() {
        return vec![at(match address {
            std::net::IpAddr::V6(v6) => format!("[{v6}]"),
            v4 => v4.to_string(),
        })];
    }
    let mut urls: Vec<String> = host::addresses()
        .into_iter()
        .filter(std::net::IpAddr::is_ipv4)
        .map(|ip| at(ip.to_string()))
        .collect();
    urls.extend(host::hostname().map(|name| at(format!("{name}.local"))));
    urls
}
