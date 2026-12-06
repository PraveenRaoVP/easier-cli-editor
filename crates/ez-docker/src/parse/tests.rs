//! Parsing tests with real (lightly trimmed) docker 29 and podman 6 output.

use super::*;

/// `docker ps -a --no-trunc --format '{{json .}}'`: one object per line, string fields.
const DOCKER_PS: &str = concat!(
    r#"{"Command":"\"docker-entrypoint.sh redis-server\"","CreatedAt":"2026-11-08 08:48:35 +0530 IST","HealthStatus":"none","ID":"e34a4940e5096829a2d4e1a929463585ae331cfc765e26667c7507bcbe801625","Image":"redis:8.6-alpine","Labels":"com.docker.compose.config-hash=6fcd,com.docker.compose.depends_on=,com.docker.compose.oneoff=False,com.docker.compose.project=wingman,com.docker.compose.service=redis,com.docker.compose.version=5.6.0","LocalVolumes":"0","Mounts":"","Names":"wingman-redis-1","Networks":"wingman_default","Platform":{"architecture":"amd64","os":"linux"},"Ports":"","RunningFor":"4 weeks ago","Size":"0B","State":"exited","Status":"Exited (0) 3 weeks ago"}"#,
    "\n",
    r#"{"Command":"\"/mailpit\"","CreatedAt":"2026-11-08 08:48:35 +0530 IST","HealthStatus":"unhealthy","ID":"32803507168a","Image":"axllent/mailpit:v1.31.5","Labels":"org.opencontainers.image.description=An email tool, with commas,org.opencontainers.image.title=Mailpit","LocalVolumes":"0","Mounts":"","Names":"mailpit,mailpit-alias","Networks":"bridge","Ports":"7333/tcp, 0.0.0.0:8333->8333/tcp, [::]:8333->8333/tcp, 127.0.0.1:9000-9001->9000-9001/udp","RunningFor":"4 weeks ago","Size":"0B","State":"running","Status":"Up 2 hours (unhealthy)"}"#,
    "\n",
);

/// `podman ps -a --format json`: a pretty-printed array with typed fields.
const PODMAN_PS: &str = r#"[
  {
    "AutoRemove": false,
    "Command": ["sleep", "300"],
    "CreatedAt": "1 second ago",
    "Exited": false,
    "ExitedAt": -62135596800,
    "ExitCode": 0,
    "ExposedPorts": null,
    "Id": "a2382340788cc35676850badb6a0eb8512b565429682f12402db8fa8651dd6df",
    "Image": "docker.io/library/redis:8.6-alpine",
    "ImageID": "",
    "IsInfra": false,
    "Labels": {
      "com.docker.compose.project": "demo",
      "com.docker.compose.service": "web"
    },
    "Mounts": ["/data"],
    "Names": ["ez-sample"],
    "Namespaces": {},
    "Networks": [],
    "Pid": 254744,
    "Pod": "",
    "PodName": "",
    "Ports": [
      {"host_ip": "", "container_port": 80, "host_port": 18080, "range": 1, "protocol": "tcp"},
      {"host_ip": "127.0.0.1", "container_port": 5000, "host_port": 15000, "range": 2, "protocol": "udp"}
    ],
    "Restarts": 0,
    "Size": null,
    "StartedAt": 1796525879,
    "State": "running",
    "Status": "Up 1 second",
    "Created": 1796525879
  },
  {
    "Command": null,
    "CreatedAt": "2 hours ago",
    "Id": "bbbb2340788cc35676850badb6a0eb8512b565429682f12402db8fa8651dd6df",
    "Image": "quay.io/x/y:1",
    "Labels": null,
    "Names": ["stopped"],
    "Ports": null,
    "State": "exited",
    "Status": "Exited (137) 2 hours ago",
    "Created": 1796518679
  }
]
"#;

#[test]
fn records_lines_and_arrays() {
    assert!(parse_json_records("").unwrap().is_empty());
    assert!(parse_json_records("[]\n").unwrap().is_empty());
    assert_eq!(parse_json_records("{\"a\":1}\n{\"a\":2}\n").unwrap().len(), 2);
    assert_eq!(parse_json_records("[{\"a\":1},\n {\"a\":2}]").unwrap().len(), 2);
    assert!(parse_json_records("not json").is_err());
}

#[test]
fn docker_ps() {
    let cs = parse_containers(DOCKER_PS).unwrap();
    assert_eq!(cs.len(), 2);
    let redis = &cs[0];
    assert_eq!(redis.short_id(), "e34a4940e509");
    assert_eq!(redis.name(), "wingman-redis-1");
    assert_eq!(redis.image, "redis:8.6-alpine");
    assert_eq!(redis.command, "docker-entrypoint.sh redis-server");
    assert_eq!(redis.state, ContainerState::Exited);
    assert!(!redis.is_running());
    assert_eq!(redis.status, "Exited (0) 3 weeks ago");
    assert!(redis.ports.is_empty());
    assert_eq!(redis.health, None);
    assert_eq!(redis.compose_project.as_deref(), Some("wingman"));
    assert_eq!(redis.compose_service.as_deref(), Some("redis"));
    assert_eq!(redis.label("com.docker.compose.depends_on"), Some(""));
    assert_eq!(redis.created, "2026-11-08 08:48:35 +0530 IST");
    // 2026-11-08T03:18:35Z
    assert_eq!(redis.created_unix, Some(1_794_107_915));

    let mp = &cs[1];
    assert_eq!(mp.names, ["mailpit", "mailpit-alias"]);
    assert_eq!(mp.state, ContainerState::Running);
    assert_eq!(mp.health.as_deref(), Some("unhealthy"));
    assert_eq!(mp.label("org.opencontainers.image.description"), Some("An email tool, with commas"));
    assert_eq!(mp.label("org.opencontainers.image.title"), Some("Mailpit"));
    let ports: Vec<String> = mp.ports.iter().map(ToString::to_string).collect();
    assert_eq!(
        ports,
        [
            "7333/tcp",
            "0.0.0.0:8333->8333/tcp",
            "[::]:8333->8333/tcp",
            "127.0.0.1:9000->9000/udp",
            "127.0.0.1:9001->9001/udp"
        ]
    );
    assert_eq!(mp.ports[0], Port { host_ip: None, host_port: None, container_port: 7333, protocol: "tcp".into() });
    assert_eq!(mp.ports[2].host_ip.as_deref(), Some("::"));
}

#[test]
fn podman_ps() {
    let cs = parse_containers(PODMAN_PS).unwrap();
    assert_eq!(cs.len(), 2);
    let c = &cs[0];
    assert_eq!(c.id.len(), 64);
    assert_eq!(c.name(), "ez-sample");
    assert_eq!(c.command, "sleep 300");
    assert_eq!(c.state, ContainerState::Running);
    assert_eq!(c.created, "1 second ago");
    assert_eq!(c.created_unix, Some(1_796_525_879));
    assert_eq!(c.compose_project.as_deref(), Some("demo"));
    assert_eq!(c.compose_service.as_deref(), Some("web"));
    let ports: Vec<String> = c.ports.iter().map(ToString::to_string).collect();
    assert_eq!(ports, ["18080->80/tcp", "127.0.0.1:15000->5000/udp", "127.0.0.1:15001->5001/udp"]);
    let s = &cs[1];
    assert_eq!(s.state, ContainerState::Exited);
    assert!(s.labels.is_empty() && s.ports.is_empty() && s.command.is_empty());
    assert_eq!(s.compose_project, None);
}

#[test]
fn images() {
    let docker = concat!(
        r#"{"Containers":"1","CreatedAt":"2026-11-08 08:48:30 +0530 IST","CreatedSince":"4 weeks ago","Digest":"<none>","ID":"828a26b41b5a","Repository":"wingman-postgres","SharedSize":"N/A","Size":"964MB","Tag":"latest","UniqueSize":"N/A"}"#,
        "\n",
        r#"{"Containers":"N/A","CreatedAt":"2025-10-01 10:00:00 +0000 UTC","CreatedSince":"2 months ago","ID":"0123456789ab","Repository":"<none>","Size":"1.5GB","Tag":"<none>"}"#,
    );
    let im = parse_images(docker).unwrap();
    assert_eq!(im[0].reference(), "wingman-postgres:latest");
    assert_eq!(im[0].size, "964MB");
    assert_eq!(im[0].size_bytes, Some(964_000_000));
    assert_eq!(im[0].containers, Some(1));
    assert!(!im[0].dangling);
    assert!(im[1].dangling);
    assert_eq!(im[1].containers, None);
    assert_eq!(im[1].reference(), "0123456789ab");
    assert_eq!(im[1].created_unix, Some(1_759_312_800));

    let podman = r#"[
      {"Id":"c343030a535c8c2e430e038f25cca7cfa7497a2b290f12ba2f9003bdfb3086b9","ParentId":"",
       "RepoTags":["docker.io/library/redis:8.6-alpine"],"RepoDigests":["docker.io/library/redis@sha256:aa"],
       "Size":35300000,"SharedSize":0,"VirtualSize":35300000,"Labels":null,"Containers":2,
       "Names":["docker.io/library/redis:8.6-alpine"],"Digest":"sha256:aa","Created":1762000000,
       "CreatedAt":"2025-11-01T12:26:40Z"},
      {"Id":"deadbeefdeadbeefdeadbeef","RepoTags":null,"Size":512,"Containers":0,"Dangling":true,"Created":1762000000},
      {"Id":"feedface","RepoTags":["localhost:5000/team/app:dev"],"Size":2048000000,"Created":1762000000}
    ]"#;
    let im = parse_images(podman).unwrap();
    assert_eq!(im[0].repository, "docker.io/library/redis");
    assert_eq!(im[0].tag, "8.6-alpine");
    assert_eq!(im[0].size, "35.3MB");
    assert_eq!(im[0].size_bytes, Some(35_300_000));
    assert_eq!(im[0].containers, Some(2));
    assert_eq!(im[0].created_unix, Some(1_762_000_000));
    assert!(im[1].dangling);
    assert_eq!(im[1].size, "512B");
    assert_eq!(im[1].reference(), "deadbeefdead");
    assert_eq!((im[2].repository.as_str(), im[2].tag.as_str()), ("localhost:5000/team/app", "dev"));
    assert_eq!(im[2].size, "2.05GB");
}

#[test]
fn volumes_and_networks() {
    let dv = r#"{"Availability":"N/A","Driver":"local","Group":"N/A","Labels":"com.docker.volume.anonymous=","Links":"N/A","Mountpoint":"/var/lib/docker/volumes/e43a/_data","Name":"e43a","Scope":"local","Size":"N/A","Status":"N/A"}"#;
    let v = parse_volumes(dv).unwrap();
    assert_eq!(v[0].name, "e43a");
    assert_eq!(v[0].labels, [("com.docker.volume.anonymous".to_string(), String::new())]);
    let pv = r#"[{"Name":"ez-sample-vol","Driver":"local","Mountpoint":"/home/u/.local/share/containers/storage/volumes/ez-sample-vol/_data","CreatedAt":"2026-12-06T08:27:59.301806035+05:30","Labels":{},"Scope":"local","Options":{},"MountCount":0}]"#;
    let v = parse_volumes(pv).unwrap();
    assert_eq!((v[0].name.as_str(), v[0].driver.as_str(), v[0].scope.as_str()), ("ez-sample-vol", "local", "local"));

    let dn = r#"{"CreatedAt":"2026-12-05 12:09:51.00215838 +0530 IST","Driver":"bridge","ID":"46039aba6623","IPv4":"true","IPv6":"false","Internal":"false","Labels":"","Name":"bridge","Scope":"local"}"#;
    let n = parse_networks(dn).unwrap();
    assert_eq!((n[0].id.as_str(), n[0].name.as_str(), n[0].driver.as_str()), ("46039aba6623", "bridge", "bridge"));
    assert!(!n[0].internal);
    let pn = r#"[{"name":"podman","id":"2f259bab93aa","driver":"bridge","network_interface":"podman0","created":"2026-12-06T08:19:37.928049418+05:30","subnets":[{"subnet":"10.88.0.0/16","gateway":"10.88.0.1"}],"ipv6_enabled":false,"internal":true,"dns_enabled":false}]"#;
    let n = parse_networks(pn).unwrap();
    assert_eq!((n[0].id.as_str(), n[0].name.as_str(), n[0].scope.as_str()), ("2f259bab93aa", "podman", "local"));
    assert!(n[0].internal);
}

#[test]
fn stats() {
    let docker = r#"{"BlockIO":"0B / 0B","CPUPerc":"0.25%","Container":"e34a4940e509","ID":"e34a4940e509","MemPerc":"0.05%","MemUsage":"7.5MiB / 15.35GiB","Name":"wingman-redis-1","NetIO":"1.2kB / 0B","PIDs":"6"}"#;
    let s = parse_stats(docker).unwrap();
    assert_eq!(s[0].id, "e34a4940e509");
    assert_eq!(s[0].name, "wingman-redis-1");
    assert_eq!(s[0].cpu_percent, Some(0.25));
    assert_eq!(s[0].mem_percent, Some(0.05));
    assert_eq!(s[0].mem_usage, "7.5MiB / 15.35GiB");
    assert_eq!(s[0].pids, Some(6));
    let podman = r#"[{"id":"a2382340788c","name":"ez-sample","cpu_time":"2.679ms","cpu_percent":"0.25%","avg_cpu":"0.25%","mem_usage":"299kB / 16.48GB","mem_percent":"0.00%","net_io":"456B / 856B","block_io":"0B / 0B","pids":"1"}]"#;
    let s = parse_stats(podman).unwrap();
    assert_eq!(s[0].id, "a2382340788c");
    assert_eq!(s[0].cpu_percent, Some(0.25));
    assert_eq!(s[0].mem_percent, Some(0.0));
    assert_eq!(s[0].net_io, "456B / 856B");
    assert_eq!(s[0].block_io, "0B / 0B");
    assert_eq!(s[0].pids, Some(1));
    assert!(parse_stats("").unwrap().is_empty());
}

#[test]
fn inspect_podman_and_docker() {
    let podman = r#"[{"Id":"a2382340788cc356","Name":"ez-sample","ImageName":"docker.io/library/redis:8.6-alpine",
      "State":{"Status":"running","Running":true,"Health":null},
      "Config":{"Env":["PATH=/usr/bin:/bin","FOO=bar,baz","EMPTY=","NOVALUE"],"Image":"docker.io/library/redis:8.6-alpine"},
      "Mounts":[{"Type":"volume","Name":"ez-sample-vol","Source":"/vols/ez-sample-vol/_data","Destination":"/data","Driver":"local","RW":true}],
      "NetworkSettings":{"Ports":{"80/tcp":[{"HostIp":"0.0.0.0","HostPort":"18080"}],"53/udp":null}}}]"#;
    let i = parse_inspect(podman).unwrap();
    assert_eq!(i.name, "ez-sample");
    assert_eq!(i.state, ContainerState::Running);
    assert_eq!(i.image, "docker.io/library/redis:8.6-alpine");
    assert_eq!(
        i.env,
        [
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            ("FOO".into(), "bar,baz".into()),
            ("EMPTY".into(), "".into()),
            ("NOVALUE".into(), "".into())
        ]
    );
    assert_eq!(
        i.mounts,
        [Mount {
            kind: "volume".into(),
            name: Some("ez-sample-vol".into()),
            source: "/vols/ez-sample-vol/_data".into(),
            destination: "/data".into(),
            read_write: true
        }]
    );
    let mut ports: Vec<String> = i.ports.iter().map(ToString::to_string).collect();
    ports.sort();
    assert_eq!(ports, ["0.0.0.0:18080->80/tcp", "53/udp"]);
    assert_eq!(i.health, None);
    assert!(i.raw.starts_with("{\n") && i.raw.contains("\"ez-sample\""));

    let docker = r#"[{"Id":"e34a","Name":"/wingman-db-1","Image":"sha256:c343",
      "State":{"Status":"running","Running":true,"Health":{"Status":"unhealthy","FailingStreak":3,
        "Log":[{"ExitCode":1,"Output":"first"},{"ExitCode":1,"Output":"connection refused\n"}]}},
      "Config":{"Env":["A=1"],"Image":"postgres:17"},
      "Mounts":[{"Type":"bind","Source":"/src","Destination":"/app","Mode":"ro","RW":false}],
      "NetworkSettings":{"Ports":{}}}]"#;
    let i = parse_inspect(docker).unwrap();
    assert_eq!(i.name, "wingman-db-1");
    assert_eq!(i.image, "postgres:17");
    let h = i.health.unwrap();
    assert_eq!((h.status.as_str(), h.failing_streak), ("unhealthy", 3));
    assert_eq!(h.last_output.as_deref(), Some("connection refused\n"));
    assert!(!i.mounts[0].read_write);
    assert_eq!(i.mounts[0].name, None);
    assert!(parse_inspect("[]").is_err());
}

#[test]
fn helpers() {
    assert_eq!(parse_timestamp("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(parse_timestamp("2026-12-06T08:27:59.28213921+05:30"), Some(1_796_525_879));
    assert_eq!(parse_timestamp("2000-03-01 00:00:00 -0100 X"), Some(951_872_400));
    assert_eq!(parse_timestamp("4 weeks ago"), None);
    assert_eq!(parse_size("7.5MiB"), Some(7_864_320));
    assert_eq!(parse_size("0B"), Some(0));
    assert_eq!(parse_size("N/A"), None);
    assert_eq!(format_size(999), "999B");
    assert_eq!(format_size(1_000), "1.00kB");
    assert_eq!(format_size(964_000_000), "964MB");
    assert_eq!(parse_ports("8000-8001/tcp").len(), 2);
    assert_eq!(parse_ports(":::8080->80/tcp")[0].host_ip.as_deref(), Some("::"));
    assert!(parse_ports("").is_empty());
}
