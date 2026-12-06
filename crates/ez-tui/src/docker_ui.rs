//! The container screen (`:docker`): containers, compose services, images,
//! volumes and networks, plus environment profiles (`:profile`).
//!
//! Listing and short actions run on background threads; long-running ones
//! (logs, shells, `compose up`, builds, pulls) open a terminal tab.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ez_core::{Key, KeyCode};
use ez_docker::compose::{Compose, ComposeAction, ComposeService};
use ez_docker::profiles::{Profiles, ResolvedProfile};
use ez_docker::{Container, ContainerAction, Image, Network, Runtime, Volume};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

use crate::app::{App, Hit};
use crate::render::{fill, put_str};
use crate::ui::{Confirm, ConfirmAction, InfoPopup, Overlay, PickAction, PickItem, Picker};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerTab {
    Containers,
    Compose,
    Images,
    Volumes,
    Networks,
}

const TABS: [DockerTab; 5] =
    [DockerTab::Containers, DockerTab::Compose, DockerTab::Images, DockerTab::Volumes, DockerTab::Networks];

impl DockerTab {
    fn index(self) -> usize {
        TABS.iter().position(|t| *t == self).unwrap_or(0)
    }
    fn label(self) -> &'static str {
        match self {
            DockerTab::Containers => "Containers",
            DockerTab::Compose => "Compose",
            DockerTab::Images => "Images",
            DockerTab::Volumes => "Volumes",
            DockerTab::Networks => "Networks",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerHit {
    Tab(DockerTab),
    Row(usize),
    Refresh,
    Up,
    Down,
    Profile,
    Close,
    List,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerConfirm {
    RemoveContainer(String),
    RemoveImage(String),
    PruneImages,
    RemoveVolume(String),
    RemoveNetwork(String),
    ComposeDown { volumes: bool },
}

/// Everything listed in one refresh.
#[derive(Default)]
struct Snapshot {
    containers: Vec<Container>,
    services: Vec<ComposeService>,
    images: Vec<Image>,
    volumes: Vec<Volume>,
    networks: Vec<Network>,
    compose_error: Option<String>,
}

#[derive(Default)]
pub struct DockerState {
    pub open: bool,
    pub tab: Option<DockerTab>,
    runtime: Option<Result<Runtime, String>>,
    snap: Snapshot,
    sel: [usize; 5],
    scroll: [usize; 5],
    list_h: usize,
    loading: bool,
    busy: Option<String>,
    last_refresh: Option<Instant>,
    /// Active environment profile.
    pub profile: Option<String>,
}

impl DockerState {
    fn tab(&self) -> DockerTab {
        self.tab.unwrap_or(DockerTab::Containers)
    }

    fn len(&self) -> usize {
        match self.tab() {
            DockerTab::Containers => self.snap.containers.len(),
            DockerTab::Compose => self.snap.services.len(),
            DockerTab::Images => self.snap.images.len(),
            DockerTab::Volumes => self.snap.volumes.len(),
            DockerTab::Networks => self.snap.networks.len(),
        }
    }

    fn sel(&self) -> usize {
        self.sel[self.tab().index()].min(self.len().saturating_sub(1))
    }
}

impl App {
    // ------------------------------------------------------------------
    // Profiles
    // ------------------------------------------------------------------

    /// The active profile, resolved now (env files are re-read each time).
    pub fn resolved_profile(&self) -> Option<ResolvedProfile> {
        let name = self.docker.profile.as_deref()?;
        Profiles::load(&self.root).ok()?.resolve(name).ok()
    }

    /// Environment of the active profile, for terminals, tasks and debuggers.
    pub fn profile_env(&self) -> Vec<(String, String)> {
        self.resolved_profile().map(|p| p.env).unwrap_or_default()
    }

    /// Pick up the workspace's default profile.
    pub fn load_default_profile(&mut self) {
        self.docker.profile = Profiles::load(&self.root).ok().and_then(|p| p.default_name().map(str::to_string));
    }

    /// `:profile [name|none]`.
    pub fn profile_command(&mut self, arg: &str) {
        let profiles = match Profiles::load(&self.root) {
            Ok(p) => p,
            Err(e) => return self.err(format!("{}: {e}", Profiles::path(&self.root).display())),
        };
        if arg == "none" || arg == "off" {
            self.docker.profile = None;
            return self.msg("No environment profile");
        }
        if arg.is_empty() {
            if profiles.is_empty() {
                return self.err(format!(
                    "No profiles: define [profile.<name>] in {}",
                    ez_workspace::display_path(&Profiles::path(&self.root), &self.root)
                ));
            }
            let mut items: Vec<PickItem> = profiles
                .names()
                .into_iter()
                .map(|n| {
                    let active = self.docker.profile.as_deref() == Some(n);
                    let desc = profiles.get(n).and_then(|p| p.description.clone()).unwrap_or_default();
                    PickItem::new(
                        &format!("{}{n}", if active { "● " } else { "  " }),
                        &desc,
                        PickAction::RunCommand(format!("profile {n}")),
                    )
                })
                .collect();
            items.push(PickItem::new("  none", "no profile", PickAction::RunCommand("profile none".into())));
            self.overlay = Overlay::Picker(Picker::new("Environment profile", items, false));
            return;
        }
        match profiles.resolve(arg) {
            Ok(p) => {
                self.docker.profile = Some(arg.to_string());
                let mut msg = format!("Profile {arg}: {} variables for new terminals, tasks and compose", p.env.len());
                if let Some(w) = p.warnings.first() {
                    msg = format!("{msg} ({w})");
                }
                self.msg(msg);
                if self.docker.open {
                    self.docker_refresh();
                }
            }
            Err(e) => self.err(e.to_string()),
        }
    }

    // ------------------------------------------------------------------
    // Screen
    // ------------------------------------------------------------------

    pub fn open_docker(&mut self, tab: Option<DockerTab>) {
        self.blur();
        if self.git.open {
            self.close_git();
        }
        self.docker.open = true;
        if tab.is_some() {
            self.docker.tab = tab;
        }
        self.focus = crate::app::Focus::Editor;
        self.docker_refresh();
    }

    pub fn close_docker(&mut self) {
        self.docker.open = false;
    }

    fn compose_for(&self, rt: &Runtime) -> Option<Result<Compose, String>> {
        let found = ez_docker::compose::discover(&self.root);
        if found.files.is_empty() {
            return None;
        }
        Some(Compose::new(rt, &self.root).map_err(|e| e.to_string()).map(|c| match self.resolved_profile() {
            Some(p) => c.apply_profile(&p),
            None => c,
        }))
    }

    pub fn docker_refresh(&mut self) {
        if self.docker.loading {
            return;
        }
        self.docker.loading = true;
        let runtime = match &self.docker.runtime {
            Some(Ok(rt)) => Some(rt.clone()),
            _ => None,
        };
        let root = self.root.clone();
        let profile = self.resolved_profile();
        self.events.clone().spawn(
            move || {
                let rt = match runtime {
                    Some(rt) => rt,
                    None => match Runtime::detect() {
                        Ok(rt) => rt,
                        Err(e) => return (Err(e.to_string()), Snapshot::default()),
                    },
                };
                let mut snap = Snapshot {
                    containers: rt.containers(true).unwrap_or_default(),
                    images: rt.images().unwrap_or_default(),
                    volumes: rt.volumes().unwrap_or_default(),
                    networks: rt.networks().unwrap_or_default(),
                    ..Snapshot::default()
                };
                if !ez_docker::compose::discover(&root).files.is_empty() {
                    match Compose::new(&rt, &root) {
                        Ok(c) => {
                            let c = match &profile {
                                Some(p) => c.apply_profile(p),
                                None => c,
                            };
                            match c.services() {
                                Ok(s) => snap.services = s,
                                Err(e) => snap.compose_error = Some(e.to_string()),
                            }
                        }
                        Err(e) => snap.compose_error = Some(e.to_string()),
                    }
                }
                (Ok(rt), snap)
            },
            |app, (rt, snap)| {
                app.docker.loading = false;
                app.docker.last_refresh = Some(Instant::now());
                if let Err(e) = &rt {
                    app.log("docker", e, true);
                }
                app.docker.runtime = Some(rt);
                app.docker.snap = snap;
            },
        );
    }

    /// Refresh now and then while the screen is open.
    pub fn docker_after_events(&mut self) {
        if self.docker.open
            && !self.docker.loading
            && self.docker.last_refresh.is_some_and(|t| t.elapsed() > Duration::from_secs(4))
        {
            self.docker_refresh();
        }
    }

    pub fn docker_wants_wakeup(&self) -> bool {
        self.docker.open
    }

    fn runtime(&mut self) -> Option<Runtime> {
        match &self.docker.runtime {
            Some(Ok(rt)) => Some(rt.clone()),
            Some(Err(e)) => {
                let e = e.clone();
                self.err(e);
                None
            }
            None => None,
        }
    }

    /// Run a short command in the background, then refresh.
    fn docker_run(&mut self, what: String, work: impl FnOnce() -> anyhow::Result<ez_docker::Output> + Send + 'static) {
        self.docker.busy = Some(what.clone());
        self.events.clone().spawn(work, move |app, res| {
            app.docker.busy = None;
            match res {
                Ok(out) if out.success() => app.msg(format!("{what}: done")),
                Ok(out) => {
                    let text = out.combined();
                    app.log("docker", &text, true);
                    app.err(format!("{what}: {}", text.lines().last().unwrap_or("failed")));
                }
                Err(e) => {
                    app.log("docker", &e.to_string(), true);
                    app.err(format!("{what}: {e}"));
                }
            }
            app.docker.loading = false;
            app.docker_refresh();
        });
    }

    /// Run an argv in a new terminal tab (with the active profile's env).
    fn docker_terminal(&mut self, title: &str, argv: &[String], cwd: Option<PathBuf>, env: Vec<(String, String)>) {
        let mut cmd: Vec<String> = env.iter().map(|(k, v)| format!("{k}={}", crate::term_ui::sh_quote(v))).collect();
        if !cmd.is_empty() {
            cmd.insert(0, "env".into());
        }
        cmd.extend(argv.iter().map(|a| crate::term_ui::sh_quote(a)));
        let cwd = cwd.unwrap_or_else(|| self.root.clone());
        if self.new_terminal_in(None, Some(cmd.join(" ")), Some(title.to_string()), cwd).is_some() {
            self.show_panel(crate::panel::PanelTab::Terminal, true);
        }
    }

    fn selected_container(&self) -> Option<Container> {
        match self.docker.tab() {
            DockerTab::Containers => self.docker.snap.containers.get(self.docker.sel()).cloned(),
            DockerTab::Compose => {
                self.docker.snap.services.get(self.docker.sel()).and_then(|s| s.containers.first().cloned())
            }
            _ => None,
        }
    }

    fn compose_action(&mut self, action: ComposeAction) {
        let Some(rt) = self.runtime() else { return };
        let compose = match self.compose_for(&rt) {
            Some(Ok(c)) => c,
            Some(Err(e)) => return self.err(e),
            None => return self.err("No compose file in this workspace"),
        };
        if action.is_long_running() {
            let argv = compose.argv_for(&action);
            let title = argv.iter().skip(1).take(3).cloned().collect::<Vec<_>>().join(" ");
            self.docker_terminal(&title, &argv, Some(compose.dir().to_path_buf()), compose.extra_env().to_vec());
        } else {
            let what = compose.argv_for(&action).join(" ");
            self.docker_run(what, move || compose.run(&action));
        }
    }

    /// `:compose up|down|logs|ps`.
    pub fn compose_command(&mut self, args: &str) {
        if self.docker.runtime.is_none() {
            // Detect synchronously once: the command needs an engine now.
            self.docker.runtime = Some(Runtime::detect().map_err(|e| e.to_string()));
        }
        match args {
            "up" | "" => self.compose_action(ComposeAction::Up { service: None, build: false }),
            "build" => self.compose_action(ComposeAction::Up { service: None, build: true }),
            "down" => self.docker_confirm_dialog(
                "Compose down",
                "Stop and remove the compose project's containers and networks?",
                vec![
                    ("Down".into(), DockerConfirm::ComposeDown { volumes: false }),
                    ("Down + volumes".into(), DockerConfirm::ComposeDown { volumes: true }),
                ],
            ),
            "logs" => self.compose_action(ComposeAction::Logs { service: None, follow: true, tail: Some(200) }),
            "ps" => self.open_docker(Some(DockerTab::Compose)),
            _ => self.err(format!("E475: Invalid argument: {args}")),
        }
    }

    fn selected_service(&self) -> Option<String> {
        (self.docker.tab() == DockerTab::Compose)
            .then(|| self.docker.snap.services.get(self.docker.sel()).map(|s| s.name.clone()))
            .flatten()
    }

    pub fn docker_key(&mut self, key: Key) {
        let tab = self.docker.tab();
        let n = self.docker.len();
        let sel = self.docker.sel();
        let ti = tab.index();
        let h = self.docker.list_h.max(1);
        let moved = match key.code {
            KeyCode::Char('j') | KeyCode::Down => Some((sel + 1).min(n.saturating_sub(1))),
            KeyCode::Char('k') | KeyCode::Up => Some(sel.saturating_sub(1)),
            KeyCode::Char('g') | KeyCode::Home => Some(0),
            KeyCode::Char('G') | KeyCode::End => Some(n.saturating_sub(1)),
            KeyCode::PageDown => Some((sel + h).min(n.saturating_sub(1))),
            KeyCode::PageUp => Some(sel.saturating_sub(h)),
            _ => None,
        };
        if let Some(m) = moved {
            self.docker.sel[ti] = m;
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return self.close_docker(),
            KeyCode::Char(c @ '1'..='5') => {
                self.docker.tab = Some(TABS[c as usize - '1' as usize]);
                return;
            }
            KeyCode::Char(']') | KeyCode::Tab => {
                self.docker.tab = Some(TABS[(ti + 1) % TABS.len()]);
                return;
            }
            KeyCode::Char('[') | KeyCode::BackTab => {
                self.docker.tab = Some(TABS[(ti + TABS.len() - 1) % TABS.len()]);
                return;
            }
            KeyCode::Char('r') => {
                self.docker.loading = false;
                return self.docker_refresh();
            }
            KeyCode::Char('?') => return self.docker_help(),
            KeyCode::Char('P') if !matches!(tab, DockerTab::Compose) => return self.profile_command(""),
            KeyCode::Char('U') => return self.compose_action(ComposeAction::Up { service: None, build: false }),
            KeyCode::Char('D') if tab != DockerTab::Images => {
                return self.docker_confirm_dialog(
                    "Compose down",
                    "Stop and remove the compose project's containers and networks?",
                    vec![
                        ("Down".into(), DockerConfirm::ComposeDown { volumes: false }),
                        ("Down + volumes".into(), DockerConfirm::ComposeDown { volumes: true }),
                    ],
                );
            }
            _ => {}
        }
        match tab {
            DockerTab::Containers | DockerTab::Compose => self.container_key(key),
            DockerTab::Images => self.image_key(key),
            DockerTab::Volumes | DockerTab::Networks => {
                if key.code == KeyCode::Char('d') {
                    let (title, item) = match tab {
                        DockerTab::Volumes => {
                            let Some(v) = self.docker.snap.volumes.get(sel) else { return };
                            ("Remove volume", DockerConfirm::RemoveVolume(v.name.clone()))
                        }
                        _ => {
                            let Some(v) = self.docker.snap.networks.get(sel) else { return };
                            ("Remove network", DockerConfirm::RemoveNetwork(v.name.clone()))
                        }
                    };
                    let name = match &item {
                        DockerConfirm::RemoveVolume(n) | DockerConfirm::RemoveNetwork(n) => n.clone(),
                        _ => String::new(),
                    };
                    self.docker_confirm_dialog(title, &format!("Remove {name}?"), vec![("Remove".into(), item)]);
                }
            }
        }
    }

    fn container_key(&mut self, key: Key) {
        let service = self.selected_service();
        let compose = self.docker.tab() == DockerTab::Compose;
        if compose {
            let action = match key.code {
                KeyCode::Char('u') | KeyCode::Enter => {
                    Some(ComposeAction::Up { service: service.clone(), build: false })
                }
                KeyCode::Char('b') => Some(ComposeAction::Up { service: service.clone(), build: true }),
                KeyCode::Char('S') => Some(ComposeAction::Stop(service.clone())),
                KeyCode::Char('R') => Some(ComposeAction::Restart(service.clone())),
                KeyCode::Char('p') => Some(ComposeAction::Pull(service.clone())),
                KeyCode::Char('l') => {
                    Some(ComposeAction::Logs { service: service.clone(), follow: true, tail: Some(200) })
                }
                _ => None,
            };
            if let Some(a) = action {
                return self.compose_action(a);
            }
        }
        let Some(c) = self.selected_container() else {
            if compose && key.code == KeyCode::Char('e') {
                self.err("The service has no container yet: press u to start it");
            }
            return;
        };
        let Some(rt) = self.runtime() else { return };
        let id = c.id.clone();
        let name = c.name().to_string();
        let action = match key.code {
            KeyCode::Char('s') if !compose => {
                Some(if c.is_running() { ContainerAction::Stop } else { ContainerAction::Start })
            }
            KeyCode::Char('R') if !compose => Some(ContainerAction::Restart),
            KeyCode::Char('p') if !compose => Some(if c.state == ez_docker::ContainerState::Paused {
                ContainerAction::Unpause
            } else {
                ContainerAction::Pause
            }),
            KeyCode::Char('K') => Some(ContainerAction::Kill),
            _ => None,
        };
        if let Some(a) = action {
            let what = format!("{a:?} {name}").to_lowercase();
            return self.docker_run(what, move || rt.container_action(&id, a));
        }
        match key.code {
            KeyCode::Char('l') if !compose => {
                let argv = rt.logs_argv(&id, 200);
                self.docker_terminal(&format!("logs {name}"), &argv, None, Vec::new());
            }
            KeyCode::Char('e') => {
                if !c.is_running() {
                    return self.err(format!("{name} is not running"));
                }
                let argv = rt.exec_shell_argv(&id);
                self.docker_terminal(&format!("sh {name}"), &argv, None, Vec::new());
            }
            KeyCode::Char('i') | KeyCode::Enter => {
                self.docker.busy = Some(format!("inspect {name}"));
                self.events.clone().spawn(
                    move || rt.inspect(&id),
                    move |app, res| {
                        app.docker.busy = None;
                        match res {
                            Ok(i) => {
                                app.overlay = Overlay::Info(InfoPopup::new(&format!("Inspect {name}"), &i.raw, false))
                            }
                            Err(e) => app.err(e.to_string()),
                        }
                    },
                );
            }
            KeyCode::Char('d') => self.docker_confirm_dialog(
                "Remove container",
                &format!("Remove {name}{}?", if c.is_running() { " (it is running: it will be killed)" } else { "" }),
                vec![("Remove".into(), DockerConfirm::RemoveContainer(id))],
            ),
            _ => {}
        }
    }

    fn image_key(&mut self, key: Key) {
        match key.code {
            KeyCode::Char('d') => {
                let Some(img) = self.docker.snap.images.get(self.docker.sel()) else { return };
                let r = img.reference();
                let target = if r.contains("<none>") { img.id.clone() } else { r.clone() };
                self.docker_confirm_dialog(
                    "Remove image",
                    &format!("Remove {r}?"),
                    vec![("Remove".into(), DockerConfirm::RemoveImage(target))],
                );
            }
            KeyCode::Char('x') => self.docker_confirm_dialog(
                "Prune images",
                "Remove all dangling images?",
                vec![("Prune".into(), DockerConfirm::PruneImages)],
            ),
            _ => {}
        }
    }

    fn docker_confirm_dialog(&mut self, title: &str, message: &str, buttons: Vec<(String, DockerConfirm)>) {
        let mut buttons: Vec<(String, ConfirmAction)> =
            buttons.into_iter().map(|(l, a)| (l, ConfirmAction::Docker(a))).collect();
        buttons.push(("Cancel".into(), ConfirmAction::Cancel));
        let selected = buttons.len() - 1;
        self.overlay = Overlay::Confirm(Confirm { title: title.into(), message: message.into(), buttons, selected });
    }

    pub fn docker_confirm(&mut self, c: DockerConfirm) {
        let Some(rt) = self.runtime() else { return };
        match c {
            DockerConfirm::RemoveContainer(id) => {
                self.docker_run("remove container".into(), move || rt.remove(&id, true))
            }
            DockerConfirm::RemoveImage(r) => self.docker_run(format!("remove {r}"), move || rt.remove_image(&r, false)),
            DockerConfirm::PruneImages => self.docker_run("prune images".into(), move || rt.prune_images()),
            DockerConfirm::RemoveVolume(n) => {
                self.docker_run(format!("remove volume {n}"), move || rt.remove_volume(&n))
            }
            DockerConfirm::RemoveNetwork(n) => {
                self.docker_run(format!("remove network {n}"), move || rt.remove_network(&n))
            }
            DockerConfirm::ComposeDown { volumes } => self.compose_action(ComposeAction::Down { volumes }),
        }
    }

    fn docker_help(&mut self) {
        let text = "\
Everywhere   1-5 / [ ] / Tab tabs · j/k move · r refresh · P profile · U compose up · D compose down
             Esc/q close
Containers   s start/stop · R restart · p pause/resume · K kill · d remove · l logs (terminal)
             e shell (terminal) · i/Enter inspect
Compose      u/Enter up service · b up with --build · S stop · R restart · p pull · l logs
             e shell in the service's container · i inspect it
Images       d remove · x prune dangling images
Volumes      d remove
Networks     d remove";
        self.overlay = Overlay::Info(InfoPopup::new("Container keys", text, false));
    }

    pub fn docker_click(&mut self, hit: DockerHit, double: bool) {
        match hit {
            DockerHit::Tab(t) => self.docker.tab = Some(t),
            DockerHit::Row(i) => {
                let ti = self.docker.tab().index();
                let again = self.docker.sel[ti] == i;
                self.docker.sel[ti] = i;
                if double || again {
                    self.docker_key(Key::plain(KeyCode::Char('i')));
                }
            }
            DockerHit::Refresh => {
                self.docker.loading = false;
                self.docker_refresh();
            }
            DockerHit::Up => self.compose_action(ComposeAction::Up { service: None, build: false }),
            DockerHit::Down => self.docker_key(Key::plain(KeyCode::Char('D'))),
            DockerHit::Profile => self.profile_command(""),
            DockerHit::Close => self.close_docker(),
            DockerHit::List => {}
        }
    }

    pub fn docker_scroll(&mut self, down: bool) {
        let ti = self.docker.tab().index();
        let n = self.docker.len();
        let s = &mut self.docker.sel[ti];
        *s = if down { (*s + 3).min(n.saturating_sub(1)) } else { s.saturating_sub(3) };
    }
}

// ----------------------------------------------------------------------
// Drawing
// ----------------------------------------------------------------------

pub fn draw_docker(f: &mut Frame, app: &mut App, area: Rect) {
    let t = app.theme.clone();
    fill(f.buffer_mut(), area, Style::default().bg(t.bg));
    if area.height < 6 || area.width < 40 {
        return;
    }
    // Row 0: engine bar.
    let bar = Rect { height: 1, ..area };
    let st = Style::default().bg(t.status_bg).fg(t.fg);
    fill(f.buffer_mut(), bar, st);
    let engine = match &app.docker.runtime {
        Some(Ok(rt)) => format!("{} {}", rt.program(), rt.version()),
        Some(Err(_)) => "no container engine".into(),
        None => "detecting…".into(),
    };
    let mut x =
        put_str(f.buffer_mut(), bar.x + 1, bar.y, &format!("🐳 {engine}"), bar.width, st.add_modifier(Modifier::BOLD));
    x += 2;
    let profile = app.docker.profile.clone().unwrap_or_else(|| "no profile".into());
    let mut buttons =
        vec![(format!(" ⚙ {profile} ▾ "), DockerHit::Profile), (" ⟳ Refresh ".into(), DockerHit::Refresh)];
    if !ez_docker::compose::discover(&app.root).files.is_empty() {
        buttons.push((" ▲ Compose up ".into(), DockerHit::Up));
        buttons.push((" ▼ Down ".into(), DockerHit::Down));
    }
    for (label, hit) in buttons {
        let bx = x;
        x = put_str(
            f.buffer_mut(),
            x,
            bar.y,
            &label,
            bar.width.saturating_sub(x - bar.x),
            Style::default().bg(t.border).fg(t.fg),
        );
        app.hits.push(Rect { x: bx, y: bar.y, width: x - bx, height: 1 }, Hit::Docker(hit));
        x += 1;
    }
    if let Some(b) = &app.docker.busy {
        x = put_str(
            f.buffer_mut(),
            x + 1,
            bar.y,
            &format!("⟳ {b}…"),
            bar.width.saturating_sub(x - bar.x),
            st.fg(t.accent),
        );
    }
    let help = "? keys · Esc close  ×";
    let hx = (bar.x + bar.width).saturating_sub(help.chars().count() as u16 + 1);
    if hx > x {
        put_str(f.buffer_mut(), hx, bar.y, help, help.len() as u16, st.fg(t.dim));
        app.hits.push(Rect { x: bar.x + bar.width - 2, y: bar.y, width: 2, height: 1 }, Hit::Docker(DockerHit::Close));
    }
    // Row 1: tabs.
    let tabs = Rect { y: area.y + 1, height: 1, ..area };
    fill(f.buffer_mut(), tabs, Style::default().bg(t.panel_bg));
    let counts = [
        app.docker.snap.containers.len(),
        app.docker.snap.services.len(),
        app.docker.snap.images.len(),
        app.docker.snap.volumes.len(),
        app.docker.snap.networks.len(),
    ];
    let mut x = tabs.x + 1;
    for (i, tab) in TABS.iter().enumerate() {
        let active = *tab == app.docker.tab();
        let label = format!(" {} {} {} ", i + 1, tab.label(), counts[i]);
        let style = if active {
            Style::default().bg(t.bg).fg(t.accent).add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(t.panel_bg).fg(t.dim)
        };
        let bx = x;
        x = put_str(f.buffer_mut(), x, tabs.y, &label, tabs.width.saturating_sub(x - tabs.x), style);
        app.hits.push(Rect { x: bx, y: tabs.y, width: x - bx, height: 1 }, Hit::Docker(DockerHit::Tab(*tab)));
        x += 1;
    }
    let body = Rect { y: area.y + 2, height: area.height - 2, ..area };
    app.hits.push(body, Hit::Docker(DockerHit::List));
    if let Some(Err(e)) = &app.docker.runtime {
        let msg = format!("{e} — install Docker or Podman (or set EZ_CONTAINER_CLI), then press r");
        put_str(
            f.buffer_mut(),
            body.x + 2,
            body.y + 1,
            &msg,
            body.width.saturating_sub(4),
            Style::default().fg(t.error),
        );
        return;
    }
    draw_list(f, app, body);
}

fn draw_list(f: &mut Frame, app: &mut App, r: Rect) {
    let t = app.theme.clone();
    let tab = app.docker.tab();
    let (header, rows): (String, Vec<(String, Option<ratatui::style::Color>)>) = match tab {
        DockerTab::Containers => (
            format!("{:<2}{:<28} {:<34} {:<24} {}", "", "NAME", "IMAGE", "STATUS", "PORTS"),
            app.docker
                .snap
                .containers
                .iter()
                .map(|c| {
                    let ports: Vec<String> =
                        c.ports.iter().filter(|p| p.host_port.is_some()).map(|p| p.to_string()).collect();
                    let color = if c.is_running() { t.git_added } else { t.dim };
                    (format!("● {:<28} {:<34} {:<24} {}", c.name(), c.image, c.status, ports.join(", ")), Some(color))
                })
                .collect(),
        ),
        DockerTab::Compose => (
            format!("{:<2}{:<24} {:<34} {:<22} {}", "", "SERVICE", "IMAGE / BUILD", "STATE", "PORTS"),
            app.docker
                .snap
                .services
                .iter()
                .map(|s| {
                    let def = s.def.as_ref();
                    let image =
                        def.and_then(|d| d.image.clone().or_else(|| d.build.as_ref().map(|b| format!("build: {b}"))));
                    let ports = def.map(|d| d.ports.join(", ")).unwrap_or_default();
                    let color = if s.is_running() {
                        t.git_added
                    } else if !s.enabled {
                        t.border
                    } else {
                        t.dim
                    };
                    (
                        format!("● {:<24} {:<34} {:<22} {}", s.name, image.unwrap_or_default(), s.summary(), ports),
                        Some(color),
                    )
                })
                .collect(),
        ),
        DockerTab::Images => (
            format!("{:<50} {:<14} {:<12} {}", "IMAGE", "ID", "SIZE", "CREATED"),
            app.docker
                .snap
                .images
                .iter()
                .map(|i| {
                    let id: String = i.id.trim_start_matches("sha256:").chars().take(12).collect();
                    (format!("{:<50} {:<14} {:<12} {}", i.reference(), id, i.size, i.created), None)
                })
                .collect(),
        ),
        DockerTab::Volumes => (
            format!("{:<50} {:<10} {}", "VOLUME", "DRIVER", "MOUNTPOINT"),
            app.docker
                .snap
                .volumes
                .iter()
                .map(|v| (format!("{:<50} {:<10} {}", v.name, v.driver, v.mountpoint), None))
                .collect(),
        ),
        DockerTab::Networks => (
            format!("{:<32} {:<10} {:<8} {}", "NETWORK", "DRIVER", "SCOPE", "ID"),
            app.docker
                .snap
                .networks
                .iter()
                .map(|n| {
                    let id: String = n.id.chars().take(12).collect();
                    (format!("{:<32} {:<10} {:<8} {}", n.name, n.driver, n.scope, id), None)
                })
                .collect(),
        ),
    };
    let head = Style::default().fg(t.dim).bg(t.bg).add_modifier(Modifier::BOLD);
    put_str(f.buffer_mut(), r.x + 1, r.y, &header, r.width.saturating_sub(2), head);
    let list = Rect { y: r.y + 1, height: r.height.saturating_sub(1), ..r };
    let h = list.height as usize;
    app.docker.list_h = h;
    if rows.is_empty() {
        let note = match tab {
            _ if app.docker.loading && app.docker.last_refresh.is_none() => "Loading…".to_string(),
            DockerTab::Compose => app
                .docker
                .snap
                .compose_error
                .clone()
                .unwrap_or_else(|| "No compose file (compose.yaml / docker-compose.yml) in this workspace".into()),
            _ => format!("No {}", tab.label().to_lowercase()),
        };
        put_str(
            f.buffer_mut(),
            list.x + 2,
            list.y + 1,
            &note,
            list.width.saturating_sub(4),
            Style::default().fg(t.dim),
        );
        return;
    }
    let ti = tab.index();
    let sel = app.docker.sel();
    let scroll = &mut app.docker.scroll[ti];
    if sel < *scroll {
        *scroll = sel;
    } else if sel >= *scroll + h {
        *scroll = sel + 1 - h;
    }
    let scroll = *scroll;
    for (row, (i, (text, dot))) in rows.iter().enumerate().skip(scroll).take(h).enumerate() {
        let y = list.y + row as u16;
        let bg = if i == sel { t.selection } else { t.bg };
        let style = Style::default().bg(bg).fg(t.fg);
        fill(f.buffer_mut(), Rect { y, height: 1, ..list }, style);
        match dot {
            Some(c) => {
                put_str(f.buffer_mut(), list.x + 1, y, "●", 1, style.fg(*c));
                let rest: String = text.chars().skip(1).collect();
                put_str(f.buffer_mut(), list.x + 2, y, &rest, list.width.saturating_sub(3), style);
            }
            None => {
                put_str(f.buffer_mut(), list.x + 1, y, text, list.width.saturating_sub(2), style);
            }
        }
        app.hits.push(Rect { y, height: 1, ..list }, Hit::Docker(DockerHit::Row(i)));
    }
}
