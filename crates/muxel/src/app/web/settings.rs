//! Settings → Remote → Web panel.
//!
//! These settings are a file of their own rather than part of `Settings`, so each
//! change here reads the file, changes one thing and saves it.

use super::super::settings_kit::{Block, Form, Group, Row, Seg};
use super::super::{ConfirmAction, MuxelApp, NotifKind, ago_label};
use super::Web;
use crate::i18n::{t, tf};
use anyhow::Result;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, ClipboardItem, Context, Entity, IntoElement, ParentElement, SharedString, Styled,
    Window, div,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::InputState;
use gpui_component::{ActiveTheme as _, IconName, Sizable as _, v_flex};
use muxel_core::web::{ConfigProblem, Firewall, Network, RELAY_PORTS, WebConfig, WithoutPassword};
use muxel_web::{Problem, Role, SessionInfo};
use std::net::{IpAddr, Ipv4Addr};

/// What the page shows that isn't in the settings file, as last read.
#[derive(Default)]
pub(in crate::app) struct Page {
    pub(super) has_password: bool,
    sessions: Vec<SessionInfo>,
    /// Addresses other devices can reach this computer at.
    addresses: Vec<IpAddr>,
    /// Of the certificate that muxel made, to compare on a device.
    fingerprint: Option<String>,
    /// Turned on without a password: asks for one first.
    asking: bool,
    /// The address, or the certificate, is being typed in.
    own_address: bool,
    own_certificate: bool,
    /// What was typed into the list of who may connect, but can't be on it.
    not_allowed: Option<String>,
    /// The commands to choose from that open this computer's firewall.
    firewalls: Vec<Firewall>,
}

/// A change after which other devices could use the panel without a password.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::app) enum Opening {
    TurnOn,
    Address(String),
    RemovePassword,
}

/// A field that applies when it is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) enum Field {
    Address,
    Port,
    Hostnames,
    Allowed,
    Certificate,
}

/// The highest port that leaves room for the relayed pages above it.
const LAST_PORT: u16 = u16::MAX - RELAY_PORTS;

/// Names typed with commas or spaces between them.
fn names(typed: &str) -> Vec<String> {
    let names = typed.split([',', ' ']).map(str::trim);
    names
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// Who may connect, as typed: each written the usual way and only once, or else the first
/// that is no address and no network.
fn networks(typed: &str) -> Result<Vec<String>, String> {
    let mut networks = Vec::new();
    for one in names(typed) {
        let network = Network::parse(&one).ok_or(one)?.to_string();
        if !networks.contains(&network) {
            networks.push(network);
        }
    }
    Ok(networks)
}

/// The firewalls that this computer has. It can have one where muxel doesn't look, so
/// without any it could be either.
fn firewalls() -> Vec<Firewall> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    let here = Firewall::ALL
        .into_iter()
        .filter(|firewall| crate::tmux_install::system_program(firewall.program()).is_some());
    let here: Vec<_> = here.collect();
    if here.is_empty() {
        Firewall::ALL.to_vec()
    } else {
        here
    }
}

fn problem_text(problem: &Problem) -> SharedString {
    match problem {
        Problem::Config(ConfigProblem::Address) => {
            t("The address has to be an IP address, such as 192.0.2.10.")
        }
        Problem::Config(ConfigProblem::Port) => tf(
            "Choose a port from 1 to {last}.",
            &[("last", &LAST_PORT.to_string())],
        )
        .into(),
        Problem::Config(ConfigProblem::HalfACertificate) => {
            t("Your own certificate needs both its files.")
        }
        Problem::Config(ConfigProblem::Allowed(entry)) => tf(
            "Not started: “{entry}” in the list of who may connect is neither an address nor a network.",
            &[("entry", entry)],
        )
        .into(),
        Problem::Config(ConfigProblem::NoPassword) => t(
            "Not started: it has no password. Set one below, or turn the panel off and on again to go without.",
        ),
        Problem::PortInUse(port) => tf(
            "Another program is using port {port}.",
            &[("port", &port.to_string())],
        )
        .into(),
        Problem::PortHadPages(port) => tf(
            "Port {port} has shown web pages of this computer, which a browser may still have open. Choose another one.",
            &[("port", &port.to_string())],
        )
        .into(),
        Problem::NoSuchAddress => t("This computer doesn't have that address."),
        Problem::Other(why) => why.clone().into(),
    }
}

impl Web {
    /// Read again what the page shows of the panel's secrets and this computer.
    pub(super) fn read_page(&mut self) {
        self.page.has_password = muxel_web::has_password().unwrap_or(self.page.has_password);
        self.page.sessions = muxel_web::sessions().unwrap_or_default();
        self.page.addresses = muxel_web::addresses()
            .into_iter()
            .filter(IpAddr::is_ipv4)
            .collect();
        self.page.fingerprint = muxel_web::authority_fingerprint(&self.config);
        self.page.firewalls = firewalls();
    }

    fn opens_to_others(&self, address: &str) -> bool {
        let config = WebConfig {
            address: address.to_string(),
            ..WebConfig::default()
        };
        config.address().is_some_and(|ip| !ip.is_loopback())
    }
}

impl MuxelApp {
    /// Change the panel's settings and have it follow them.
    fn change_web(&mut self, change: impl FnOnce(&mut WebConfig), cx: &mut Context<Self>) {
        let changed = muxel_store::web::load_config().and_then(|mut config| {
            change(&mut config);
            muxel_store::web::save_config(&config)?;
            Ok(config)
        });
        match changed {
            Ok(config) => self.web.config = config,
            Err(error) => self.web_failed(&error),
        }
        self.sync_web(cx);
        if let Some(running) = &self.web.running {
            running.panel.settings_changed();
        }
        cx.notify();
    }

    fn web_failed(&mut self, error: &anyhow::Error) {
        self.add_event(
            NotifKind::Error,
            t("The web panel's settings weren't saved"),
            format!("{error:#}"),
        );
    }

    fn turn_web(&mut self, on: bool, cx: &mut Context<Self>) {
        self.web.read_page();
        if on && !self.web.page.has_password && !self.web.page.asking {
            self.web.page.asking = true;
            cx.notify();
            return;
        }
        self.web.page.asking = false;
        self.change_web(|config| config.enabled = on, cx);
    }

    fn turn_web_on_without_password(&mut self, cx: &mut Context<Self>) {
        if self.web.opens_to_others(&self.web.config.address) {
            self.ask_to_open_web(Opening::TurnOn, cx);
        } else {
            self.change_web(
                |config| config.without_password = WithoutPassword::ThisComputer,
                cx,
            );
            self.turn_web(true, cx);
        }
    }

    fn choose_web_address(&mut self, address: String, cx: &mut Context<Self>) {
        if address == self.web.config.address {
            return;
        }
        if self.web.opens_to_others(&address) && !self.web.page.has_password {
            self.ask_to_open_web(Opening::Address(address), cx);
        } else {
            self.change_web(|config| config.address = address, cx);
        }
    }

    fn ask_to_open_web(&mut self, opening: Opening, cx: &mut Context<Self>) {
        self.request_confirm(
            t("Open the web panel without a password?"),
            t(
                "Any device that can reach this computer over the network could run commands as you: read your files, use your logins and drive your agents.",
            ),
            t("Open it anyway"),
            ConfirmAction::OpenWebPanel(opening),
            cx,
        );
    }

    /// The answer to [`MuxelApp::ask_to_open_web`] was yes.
    pub(in crate::app) fn open_web(&mut self, opening: Opening, cx: &mut Context<Self>) {
        self.web.page.asking = false;
        if opening == Opening::RemovePassword
            && let Err(error) = muxel_web::remove_password()
        {
            self.web_failed(&error);
            return;
        }
        self.change_web(
            |config| {
                config.without_password = WithoutPassword::Network;
                match opening {
                    Opening::TurnOn => config.enabled = true,
                    Opening::Address(address) => config.address = address,
                    Opening::RemovePassword => {}
                }
            },
            cx,
        );
        self.web.read_page();
    }

    /// Set the password in the box, and turn the panel on if that was waiting for it.
    fn save_web_password(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.settings_ui.web_password.clone();
        let password = input.read(cx).value().to_string();
        if password.is_empty() {
            return;
        }
        input.update(cx, |input, cx| input.set_value("", window, cx));
        // Hashing it is slow on purpose.
        let saved = cx
            .background_executor()
            .spawn(async move { muxel_web::set_password(&password) });
        cx.spawn(async move |this, cx| {
            let saved: Result<()> = saved.await;
            this.update(cx, |app, cx| match saved {
                Ok(()) => {
                    let on = app.web.config.enabled || app.web.page.asking;
                    app.web.page.asking = false;
                    app.change_web(
                        |config| {
                            config.enabled = on;
                            // Going without one later asks again.
                            config.without_password = WithoutPassword::Nobody;
                        },
                        cx,
                    );
                    app.web.read_page();
                }
                Err(error) => {
                    app.web_failed(&error);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn remove_web_password(&mut self, cx: &mut Context<Self>) {
        if self.web.opens_to_others(&self.web.config.address) {
            self.ask_to_open_web(Opening::RemovePassword, cx);
            return;
        }
        match muxel_web::remove_password() {
            Ok(()) => self.change_web(
                |config| config.without_password = WithoutPassword::ThisComputer,
                cx,
            ),
            Err(error) => self.web_failed(&error),
        }
        self.web.read_page();
        cx.notify();
    }

    fn sign_web_out(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = muxel_web::sign_out_all() {
            self.web_failed(&error);
        }
        self.web.read_page();
        cx.notify();
    }

    /// The answer to replacing the certificate was yes.
    pub(in crate::app) fn replace_web_certificate(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = muxel_web::reset_authority() {
            self.web_failed(&error);
        }
        if let Some(running) = &self.web.running {
            running.panel.settings_changed();
        }
        cx.notify();
    }

    /// Fill the page's fields from the settings.
    pub(in crate::app) fn load_web_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.read_web_config();
        self.web.read_page();
        let config = &self.web.config;
        self.web.page.asking = false;
        self.web.page.own_address = false;
        self.web.page.not_allowed = None;
        self.web.page.own_certificate = config.certificate.is_some();
        let ui = &self.settings_ui;
        for (input, value) in [
            (&ui.web_password, String::new()),
            (&ui.web_address, config.address.clone()),
            (&ui.web_port, config.port.to_string()),
            (&ui.web_hostnames, config.hostnames.join(", ")),
            (&ui.web_allowed, config.allowed.join(", ")),
            (
                &ui.web_certificate,
                config.certificate.clone().unwrap_or_default(),
            ),
            (&ui.web_key, config.key.clone().unwrap_or_default()),
        ] {
            input.update(cx, |input, cx| input.set_value(value, window, cx));
        }
    }

    /// Apply one of the page's fields if it differs from the settings.
    pub(in crate::app) fn apply_web_field(
        &mut self,
        field: Field,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ui = &self.settings_ui;
        let typed = |input: &Entity<InputState>| input.read(cx).value().trim().to_string();
        match field {
            Field::Address if self.web.page.own_address => {
                let address = typed(&ui.web_address);
                self.choose_web_address(address, cx);
            }
            Field::Address => {}
            Field::Port => {
                let port = typed(&ui.web_port).parse();
                match port.ok().filter(|port| (1..=LAST_PORT).contains(port)) {
                    Some(port) if port == self.web.config.port => {}
                    Some(port) => self.change_web(|config| config.port = port, cx),
                    // Shows the one in use again.
                    None => {
                        let port = self.web.config.port.to_string();
                        let input = ui.web_port.clone();
                        input.update(cx, |input, cx| input.set_value(port, window, cx));
                    }
                }
            }
            Field::Hostnames => {
                let hostnames = names(&typed(&ui.web_hostnames));
                if hostnames != self.web.config.hostnames {
                    self.change_web(|config| config.hostnames = hostnames, cx);
                }
            }
            Field::Allowed => {
                let input = ui.web_allowed.clone();
                match networks(&typed(&input)) {
                    Ok(allowed) => {
                        self.web.page.not_allowed = None;
                        // Shows what was understood.
                        let written = allowed.join(", ");
                        input.update(cx, |input, cx| input.set_value(written, window, cx));
                        if allowed != self.web.config.allowed {
                            self.change_web(|config| config.allowed = allowed, cx);
                        }
                    }
                    Err(entry) => self.web.page.not_allowed = Some(entry),
                }
                cx.notify();
            }
            Field::Certificate => {
                let files = (typed(&ui.web_certificate), typed(&ui.web_key));
                // One of them alone is somebody halfway through typing both.
                if !self.web.page.own_certificate || files.0.is_empty() || files.1.is_empty() {
                    return;
                }
                let files = (Some(files.0), Some(files.1));
                let config = &self.web.config;
                if (&files.0, &files.1) != (&config.certificate, &config.key) {
                    self.change_web(|config| (config.certificate, config.key) = files, cx);
                }
            }
        }
    }

    pub(in crate::app) fn web_blocks(&self, form: &Form, cx: &mut Context<Self>) -> Vec<Block> {
        let mut blocks = vec![
            Block::Group(Group::new("", self.web_state_rows(form, cx))),
            Block::Group(Group::new(t("Address"), self.web_address_rows(form, cx))),
            Block::Group(Group::new(
                t("Who can open it"),
                self.web_access_rows(form, cx),
            )),
            Block::Group(Group::new(
                t("Certificate"),
                self.web_certificate_rows(form, cx),
            )),
        ];
        if let Some(why) = &self.web.unreadable {
            let text = tf(
                "web.toml can't be read, so nothing here can be changed: {error}",
                &[("error", why)],
            );
            blocks.insert(
                0,
                Block::Custom(form.status(text, form.pal.danger).into_any_element()),
            );
        }
        blocks
    }

    fn web_state_rows(&self, form: &Form, cx: &mut Context<Self>) -> Vec<Row> {
        let page = &self.web.page;
        let on = self.web.config.enabled;
        let role = self.web.running.as_ref().map(|run| run.panel.status().role);
        let (ok, warn) = match role {
            _ if !on => (None, None),
            None => (Some(t("Starts when a workspace is open.")), None),
            Some(Role::Off) => (Some(t("Starting…")), None),
            Some(Role::Listening(_)) => (Some(t("On.")), None),
            Some(Role::Elsewhere) => (Some(t("On, through another muxel window.")), None),
            Some(Role::Problem(problem)) => (None, Some(problem_text(&problem))),
        };
        let running = ok.is_some();
        let mut rows = vec![
            Row::narrow(
                t("Web panel"),
                form.switch(
                    "web-on",
                    on || page.asking,
                    self.web.unreadable.is_none(),
                    cx.listener(|this, on: &bool, _w, cx| this.turn_web(*on, cx)),
                ),
            )
            .desc(t(
                "This workspace in a browser, on this computer or another device.",
            ))
            .keywords("remote control phone browser https http server")
            .ok(ok)
            .warn(warn),
        ];
        if page.asking {
            rows.push(
                Row::stacked(
                    t("Choose a password"),
                    self.web_password_controls(form, t("Set password and turn on"), cx)
                        .child(
                            Button::new("web-no-password")
                                .ghost()
                                .small()
                                .label(t("Turn on without one"))
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.turn_web_on_without_password(cx)
                                })),
                        ),
                )
                .desc(t(
                    "Whoever can open the panel can run commands as you. Without a password that includes every user of this computer. A password doesn't keep out programs that run as you, such as agents in panes.",
                )),
            );
        }
        if on && running {
            let urls = muxel_web::urls(&self.web.config);
            let list = v_flex()
                .gap_1()
                .children(urls.into_iter().enumerate().map(|(at, url)| {
                    let (open, copy) = (url.clone(), url.clone());
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            Button::new(("web-open", at))
                                .link()
                                .small()
                                .label(url)
                                .on_click(move |_e, _w, cx| cx.open_url(&open)),
                        )
                        .child(
                            Button::new(("web-copy", at))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Copy)
                                .tooltip(t("Copy"))
                                .on_click(move |_e, _w, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                                }),
                        )
                }));
            rows.push(Row::stacked(t("Open it at"), list));
        }
        rows
    }

    fn web_address_rows(&self, form: &Form, cx: &mut Context<Self>) -> Vec<Row> {
        let config = &self.web.config;
        let local = Ipv4Addr::LOCALHOST.to_string();
        let everywhere = Ipv4Addr::UNSPECIFIED.to_string();
        let mut choices = vec![
            (local, t("This computer only")),
            (everywhere, t("All networks")),
        ];
        let detected = self.web.page.addresses.iter().map(IpAddr::to_string);
        choices.extend(detected.map(|address| (address.clone(), address.into())));
        let typed = self.web.page.own_address
            || !choices
                .iter()
                .any(|(address, _)| *address == config.address);
        let mut segments: Vec<Seg> = choices
            .into_iter()
            .map(|(address, label)| {
                let selected = !typed && address == config.address;
                Seg::new(
                    label,
                    selected,
                    cx.listener(move |this, _e, _w, cx| {
                        this.web.page.own_address = false;
                        this.choose_web_address(address.clone(), cx);
                        cx.notify();
                    }),
                )
            })
            .collect();
        segments.push(Seg::new(
            t("Another address"),
            typed,
            cx.listener(|this, _e, _w, cx| {
                this.web.page.own_address = true;
                cx.notify();
            }),
        ));
        let ui = &self.settings_ui;
        let mut rows = vec![
            form.choice_row(t("Listen on"), "web-address", segments)
                .desc(t("Which networks can reach the panel."))
                .keywords("ip bind interface lan"),
        ];
        if typed {
            rows.push(Row::new(t("IP address"), form.input(&ui.web_address)));
        }
        rows.push(
            Row::new(t("Port"), form.input(&ui.web_port))
                .desc(t(
                    "The eight ports after it are for web pages of this computer. Let all of them through your firewall.",
                ))
                .keywords("bind firewall"),
        );
        rows.extend(self.web_firewall_row(cx));
        rows.extend([
            Row::new(t("Other names"), form.input(&ui.web_hostnames)).desc(t(
                "Names you open the panel by, besides this computer's own. Requests for any other name are refused.",
            ))
            .keywords("hostname domain dns"),
            Row::narrow(
                t("Also allow plain HTTP"),
                form.switch(
                    "web-http",
                    config.allow_http,
                    self.web.unreadable.is_none(),
                    cx.listener(|this, on: &bool, _w, cx| {
                        let on = *on;
                        this.change_web(|config| config.allow_http = on, cx);
                    }),
                ),
            )
            .desc(t(
                "On the same port. Off, HTTP requests are sent on to HTTPS.",
            ))
            .warn(config.allow_http.then(|| {
                t(
                    "Over HTTP, others on the network can read the password and everything the panel shows. While muxel is closed, another program on this computer can take the port and get into the panel through a page that is still open.",
                )
            }))
            .keywords("https tls ssl"),
        ]);
        rows
    }

    /// How to open this computer's firewall, if there is somebody to open it for.
    fn web_firewall_row(&self, cx: &mut Context<Self>) -> Option<Row> {
        let config = &self.web.config;
        let firewalls = &self.web.page.firewalls;
        if firewalls.is_empty() || !self.web.opens_to_others(&config.address) {
            return None;
        }
        let allowed = config.allowed().ok()?;
        let commands = firewalls
            .iter()
            .map(|firewall| firewall.command(config.port, &allowed));
        let list = v_flex()
            .w_full()
            .gap_1()
            .children(commands.enumerate().map(|(at, command)| {
                let copy = command.clone();
                div()
                    .flex()
                    .items_start()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .p_2()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().muted)
                            .text_sm()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(command),
                    )
                    .child(
                        Button::new(("web-copy-firewall", at))
                            .ghost()
                            .small()
                            .icon(IconName::Copy)
                            .tooltip(t("Copy"))
                            .on_click(move |_e, _w, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            }),
                    )
            }));
        let desc = t(
            "Run this in a terminal once, so that this computer's firewall lets other devices through. Run the new one after you change the port or who may connect.",
        );
        Some(
            Row::stacked(t("Open the firewall"), list)
                .desc(desc)
                .keywords("linux firewalld firewall-cmd ufw port"),
        )
    }

    /// The password box with its button.
    fn web_password_controls(
        &self,
        form: &Form,
        label: SharedString,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let box_w = form.control_w();
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(form.input_w(&self.settings_ui.web_password, box_w))
            .child(
                Button::new("web-password")
                    .primary()
                    .small()
                    .label(label)
                    .on_click(cx.listener(|this, _e, window, cx| {
                        this.save_web_password(window, cx);
                    })),
            )
    }

    fn web_access_rows(&self, form: &Form, cx: &mut Context<Self>) -> Vec<Row> {
        let page = &self.web.page;
        let mut rows = vec![
            Row::new(
                t("Allowed addresses"),
                form.input(&self.settings_ui.web_allowed),
            )
            .desc(t(
                "Only these can connect: addresses such as 192.0.2.7, and networks such as 192.168.1.0/24 or 192.168.1.0/255.255.255.0. Empty, every device that can reach the panel can. This computer always can.",
            ))
            .warn(page.not_allowed.as_ref().map(|entry| {
                tf(
                    "“{entry}” is neither an address nor a network, so the list stays as it was.",
                    &[("entry", entry)],
                )
                .into()
            }))
            .keywords("whitelist allowlist ip subnet mask netmask cidr network filter"),
        ];
        // While turning it on asks for one, that is the only box for it.
        if !page.asking {
            let controls = self
                .web_password_controls(form, t("Set password"), cx)
                .when(page.has_password, |controls| {
                    controls.child(
                        Button::new("web-remove-password")
                            .ghost()
                            .small()
                            .label(t("Remove"))
                            .on_click(cx.listener(|this, _e, _w, cx| this.remove_web_password(cx))),
                    )
                });
            let row = Row::stacked(t("Password"), controls).keywords("login sign in security");
            rows.push(if page.has_password {
                row.desc(t(
                    "One is set. Setting a new one signs every browser out. It doesn't keep out programs that run as you, such as agents in panes.",
                ))
            } else {
                row.warn(Some(t(
                    "None is set. Whoever can open the panel can run commands as you, and that includes every user of this computer.",
                )))
            });
        }
        if page.has_password {
            let list: AnyElement = if page.sessions.is_empty() {
                form.status(t("No browser is signed in."), form.pal.dim)
                    .into_any_element()
            } else {
                v_flex()
                    .gap_1()
                    .text_sm()
                    .children(page.sessions.iter().map(|session| {
                        let used = ago_label(i64::try_from(session.used).unwrap_or(i64::MAX));
                        div().flex().gap_2().child(session.browser.clone()).child(
                            div()
                                .text_color(form.pal.dim)
                                .child(format!("{} · {used}", session.address)),
                        )
                    }))
                    .into_any_element()
            };
            let mut row = Row::stacked(t("Signed-in browsers"), list).keywords("sessions devices");
            if !page.sessions.is_empty() {
                row = row.action(
                    Button::new("web-sign-out")
                        .outline()
                        .small()
                        .label(t("Sign everyone out"))
                        .on_click(cx.listener(|this, _e, _w, cx| this.sign_web_out(cx))),
                );
            }
            rows.push(row);
        }
        rows
    }

    fn web_certificate_rows(&self, form: &Form, cx: &mut Context<Self>) -> Vec<Row> {
        let own = self.web.page.own_certificate;
        let ui = &self.settings_ui;
        let choices = vec![
            Seg::new(
                t("Made by muxel"),
                !own,
                cx.listener(|this, _e, _w, cx| {
                    this.web.page.own_certificate = false;
                    if this.web.config.certificate.is_some() {
                        this.change_web(
                            |config| (config.certificate, config.key) = (None, None),
                            cx,
                        );
                    }
                    cx.notify();
                }),
            ),
            Seg::new(
                t("My own files"),
                own,
                cx.listener(|this, _e, _w, cx| {
                    this.web.page.own_certificate = true;
                    cx.notify();
                }),
            ),
        ];
        let mut rows = vec![
            form.choice_row(t("HTTPS certificate"), "web-certificate", choices)
                .keywords("tls ssl"),
        ];
        if own {
            rows.extend([
                Row::new(t("Certificate file"), form.input(&ui.web_certificate))
                    .desc(t("PEM, with the certificates it depends on.")),
                Row::new(t("Key file"), form.input(&ui.web_key))
                    .desc(t("PEM, without a password.")),
            ]);
            return rows;
        }
        let url = muxel_web::urls(&self.web.config).into_iter().next();
        let fingerprint = self.web.page.fingerprint.as_ref().map(|fingerprint| {
            Row::stacked(
                t("Check before you trust it"),
                // In two lines, which is how a phone shows it.
                div()
                    .text_sm()
                    .font_family(cx.theme().mono_font_family.clone())
                    .children(
                        fingerprint
                            .split_at_checked(16 * 3)
                            .map(|(first, second)| [first.to_string(), second.to_string()])
                            .into_iter()
                            .flatten(),
                    ),
            )
            .desc(t(
                "The device shows a SHA-256 fingerprint in the certificate's details. If it isn't this one, somebody else on the network answered: don't trust it.",
            ))
            .keywords("fingerprint sha256")
        });
        rows.push(
            Row::new(
                t("Trust it on a device"),
                Button::new("web-new-certificate")
                    .outline()
                    .small()
                    .label(t("Make a new one"))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.request_confirm(
                            t("Make a new certificate?"),
                            t(
                                "Every device that trusts the current one shows its warning again until it installs the new one.",
                            ),
                            t("Make a new one"),
                            ConfirmAction::ReplaceWebCertificate,
                            cx,
                        );
                    })),
            )
            .desc(tf(
                "A browser warns about it until you install it once, from {url}. It is only good for this computer's names and for addresses of private networks.",
                &[(
                    "url",
                    &format!("{}/certificate.crt", url.unwrap_or_default()),
                )],
            ))
            .keywords("warning install iphone android"),
        );
        rows.extend(fingerprint);
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::{LAST_PORT, Web, names, networks};
    use muxel_core::web::WebConfig;

    #[test]
    fn names_may_be_typed_with_commas_or_spaces() {
        assert_eq!(
            names(" one.example, two.example  three "),
            ["one.example", "two.example", "three"]
        );
        assert!(names(" , ").is_empty());
    }

    #[test]
    fn who_may_connect_is_written_the_usual_way() {
        let typed = "192.168.1.20/255.255.255.0, 10.0.0.9 192.168.1.0/24";
        assert_eq!(networks(typed).unwrap(), ["192.168.1.0/24", "10.0.0.9"]);
        assert!(networks(" ").unwrap().is_empty());
        assert_eq!(networks("10.0.0.9, home, 1.2").unwrap_err(), "home");
    }

    #[test]
    fn only_this_computers_own_address_is_closed_to_others() {
        let web = Web::default();
        for closed in ["127.0.0.1", "::1", "[::1]", "not an address"] {
            assert!(!web.opens_to_others(closed), "{closed}");
        }
        for open in ["0.0.0.0", "::", "192.0.2.10"] {
            assert!(web.opens_to_others(open), "{open}");
        }
    }

    #[test]
    fn the_last_port_offered_is_the_last_one_accepted() {
        let at = |port| {
            let config = WebConfig {
                port,
                ..WebConfig::default()
            };
            config.listen_on(true).is_ok()
        };
        assert!(at(LAST_PORT));
        assert!(!at(LAST_PORT + 1));
    }
}
