//! Live tests against the local container engine.
//!
//! * Read-only tests run whenever an engine is detected (otherwise they print a note and pass).
//! * Tests that create containers also need `EZ_DOCKER_LIVE=1` and a local image containing
//!   `sleep` (an `alpine` or `busybox` image); they never pull images.
//!
//! `EZ_CONTAINER_CLI=podman` selects podman.

use std::time::{SystemTime, UNIX_EPOCH};

use ez_docker::{Compose, ComposeAction, ContainerState, Runtime};

fn runtime() -> Option<Runtime> {
    match Runtime::detect() {
        Ok(rt) => Some(rt),
        Err(e) => {
            eprintln!("skipping: {e:#}");
            None
        }
    }
}

fn mutating_runtime() -> Option<(Runtime, String)> {
    if std::env::var("EZ_DOCKER_LIVE").as_deref() != Ok("1") {
        eprintln!("skipping: set EZ_DOCKER_LIVE=1 to create containers");
        return None;
    }
    let rt = runtime()?;
    let images = rt.images().expect("images");
    let image = images
        .iter()
        .filter(|i| !i.dangling)
        .map(|i| i.reference())
        .find(|r| r.contains("alpine") || r.contains("busybox"));
    match image {
        Some(img) => Some((rt, img)),
        None => {
            eprintln!("skipping: no local alpine/busybox image (not pulling)");
            None
        }
    }
}

fn unique(prefix: &str) -> String {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{prefix}-{}-{}", std::process::id(), n % 1_000_000_000)
}

#[test]
fn read_only_listing() {
    let Some(rt) = runtime() else { return };
    eprintln!("engine: {:?} {} ({})", rt.kind(), rt.version(), rt.program());
    let containers = rt.containers(true).expect("ps");
    let images = rt.images().expect("images");
    let volumes = rt.volumes().expect("volumes");
    let networks = rt.networks().expect("networks");
    let stats = rt.stats().expect("stats");
    eprintln!(
        "{} containers, {} images, {} volumes, {} networks, {} running (stats)",
        containers.len(),
        images.len(),
        volumes.len(),
        networks.len(),
        stats.len()
    );
    assert!(containers.iter().all(|c| !c.id.is_empty()));
    assert!(images.iter().all(|i| !i.id.is_empty()));
    assert!(!networks.is_empty(), "every engine has a default network");
    if let Some(c) = containers.first() {
        let i = rt.inspect(&c.id).expect("inspect");
        assert!(i.id.starts_with(c.short_id()) || c.id.starts_with(&i.id));
        assert!(i.raw.contains(&i.id));
        rt.logs(&c.id, 5).expect("logs");
    }
}

#[test]
fn container_lifecycle() {
    let Some((rt, image)) = mutating_runtime() else { return };
    let name = unique("ez-docker-test");
    let out = rt
        .run_args(&["run", "-d", "--name", &name, "-e", "EZ_TEST=1,2", "--entrypoint", "sleep", &image, "300"])
        .expect("run");
    let id = out.stdout.trim().to_string();
    let cleanup = || {
        let _ = rt.remove(&id, true);
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let find = || rt.containers(true).unwrap().into_iter().find(|c| c.name() == name).expect("listed");
        assert_eq!(find().state, ContainerState::Running);
        let i = rt.inspect(&name).unwrap();
        assert!(i.env.contains(&("EZ_TEST".to_string(), "1,2".to_string())));
        assert!(rt.stats().unwrap().iter().any(|s| id.starts_with(&s.id) || s.name == name));
        rt.pause(&name).unwrap();
        assert_eq!(find().state, ContainerState::Paused);
        rt.unpause(&name).unwrap();
        rt.restart(&name).unwrap();
        assert_eq!(find().state, ContainerState::Running);
        rt.kill(&name).unwrap();
        assert_ne!(find().state, ContainerState::Running);
        rt.start(&name).unwrap();
        rt.stop(&name).unwrap();
        assert_eq!(find().state, ContainerState::Exited);
        assert!(rt.remove(&name, false).is_ok());
        assert!(!rt.containers(true).unwrap().iter().any(|c| c.name() == name));
    }));
    cleanup();
    result.unwrap();
}

#[test]
fn compose_lifecycle() {
    let Some((rt, image)) = mutating_runtime() else { return };
    let Ok(cli) = Compose::detect_cli(&rt) else {
        eprintln!("skipping: no compose CLI");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("compose.yaml"),
        format!(
            "services:\n  app:\n    image: {image}\n    entrypoint: [sleep, '300']\n    environment:\n      - GREETING=${{GREETING}}\n  extra:\n    image: {image}\n    entrypoint: [sleep, '300']\n    profiles: [extra]\n"
        ),
    )
    .unwrap();
    let project = unique("ezdockertest");
    let compose = Compose::with_cli(cli, dir.path())
        .files(ez_docker::compose::discover(dir.path()).files)
        .project_name(project.clone())
        .env(vec![("GREETING".into(), "hi".into())]);
    if let Err(e) = compose.ps()
        && format!("{e:#}").contains("podman API socket")
    {
        eprintln!("skipping: {e:#}");
        return;
    }
    let down = || {
        let _ = compose.run(&ComposeAction::Down { volumes: true });
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        compose.run(&ComposeAction::Up { service: None, build: false }).expect("up");
        let services = compose.services().expect("services");
        let app = services.iter().find(|s| s.name == "app").expect("app");
        assert!(app.is_running(), "{services:?}");
        let extra = services.iter().find(|s| s.name == "extra").expect("extra");
        assert!(!extra.enabled && extra.containers.is_empty());
        let i = rt.inspect(&app.containers[0].id).unwrap();
        assert!(i.env.contains(&("GREETING".to_string(), "hi".to_string())));
        compose.run(&ComposeAction::Stop(Some("app".into()))).expect("stop");
        assert!(!compose.services().unwrap().iter().any(|s| s.is_running()));
        compose.run(&ComposeAction::Down { volumes: true }).expect("down");
        assert!(compose.ps().unwrap().is_empty());
    }));
    down();
    result.unwrap();
}
