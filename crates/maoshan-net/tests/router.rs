//! Cross-network path: two engines reach each other only through a real
//! `zenohd` router (multicast+gossip disabled, hybrid peer uplink).

use maoshan_core::model::ShareItem;
use maoshan_net::{Engine, EngineCommand, EngineConfig, EngineEvent};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use tokio::sync::mpsc;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

struct RouterGuard(Child);
impl Drop for RouterGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn engines_exchange_via_zenohd_router() {
    let zenohd = std::env::var("ZENOHD").unwrap_or_else(|_| "zenohd".into());
    if Command::new("which").arg(&zenohd).output().is_err()
        && std::path::Path::new(&zenohd).exists() == false
    {
        eprintln!("zenohd not found, skipping router test");
        return;
    }
    let port = free_port();
    let child = match Command::new(&zenohd)
        .args(["--listen", &format!("tcp/127.0.0.1:{port}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("cannot spawn zenohd ({e}), skipping");
            return;
        }
    };
    let _router = RouterGuard(child);
    // Wait until zenohd accepts TCP.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "zenohd did not start");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let tmp = |tag: &str| {
        let p = std::env::temp_dir().join(format!("maoshan-router-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap();
        p
    };
    let mk = |name: &str, seed: u8, dir: PathBuf| EngineConfig {
        device_name: name.into(),
        identity_seed: Some([seed; 32]),
        router_endpoint: Some(format!("tcp://127.0.0.1:{port}")),
        disable_multicast: true,
        download_dir: dir,
        auto_accept: true,
        ..EngineConfig::new(name, std::env::temp_dir())
    };
    let (cmd_a, mut ev_a) = {
        let (c1, c2) = mpsc::channel(64);
        let (e1, e2) = mpsc::channel(256);
        tokio::spawn(Engine::run(mk("RouterAlice", 11, tmp("a")), c2, e1));
        (c1, e2)
    };
    let (cmd_b, mut ev_b) = {
        let (c1, c2) = mpsc::channel(64);
        let (e1, e2) = mpsc::channel(256);
        tokio::spawn(Engine::run(mk("RouterBob", 12, tmp("b")), c2, e1));
        (c1, e2)
    };
    let _ = &mut ev_a;

    let bob_id = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        loop {
            let remain = deadline - tokio::time::Instant::now();
            match tokio::time::timeout(remain, ev_b.recv()).await {
                Ok(Some(EngineEvent::Devices(d))) => {
                    if let Some(x) = d.iter().find(|x| x.name == "RouterAlice") {
                        assert!(x.via_router);
                        break x.id.clone();
                    }
                }
                Ok(Some(_)) => continue,
                _ => panic!("timeout waiting for routed discovery"),
            }
        }
    };

    cmd_a
        .send(EngineCommand::Send {
            device_id: bob_id,
            items: vec![ShareItem::Clipboard("跨网剪贴板内容".into())],
        })
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let remain = deadline - tokio::time::Instant::now();
        match tokio::time::timeout(remain, ev_b.recv()).await {
            Ok(Some(EngineEvent::Completed {
                kind, saved_path, ..
            })) => {
                assert_eq!(kind, maoshan_core::model::ShareKind::Clipboard);
                assert_eq!(
                    std::fs::read_to_string(&saved_path).unwrap(),
                    "跨网剪贴板内容"
                );
                break;
            }
            Ok(Some(_)) => continue,
            _ => panic!("timeout waiting for routed clipboard transfer"),
        }
    }

    let _ = cmd_a.send(EngineCommand::Shutdown).await;
    let _ = cmd_b.send(EngineCommand::Shutdown).await;
}
