//! Two engines in one process, wired over explicit loopback Zenoh endpoints
//! (multicast disabled), exchanging signed/encrypted transfers.

use maoshan_core::model::ShareItem;
use maoshan_net::{Engine, EngineCommand, EngineConfig, EngineEvent};
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn tmpdir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("maoshan-it-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&p).unwrap();
    p
}

async fn collect_until<F: Fn(&EngineEvent) -> bool>(
    rx: &mut mpsc::Receiver<EngineEvent>,
    what: &str,
    pred: F,
) -> EngineEvent {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let remain = deadline - tokio::time::Instant::now();
        match tokio::time::timeout(remain, rx.recv()).await {
            Ok(Some(ev)) => {
                if pred(&ev) {
                    return ev;
                }
            }
            _ => panic!("timeout waiting for {what}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_engines_exchange_text_folder_and_file() {
    let dir_a = tmpdir("a");
    let dir_b = tmpdir("b");
    let port_a = free_port();
    let port_b = free_port();

    let cfg_a = EngineConfig {
        device_name: "Alice".into(),
        identity_seed: Some([1u8; 32]),
        connect_endpoints: vec![format!("tcp/127.0.0.1:{port_b}")],
        listen_endpoints: vec![format!("tcp/127.0.0.1:{port_a}")],
        listen_port: port_a,
        disable_multicast: true,
        download_dir: dir_a.clone(),
        auto_accept: true,
        ..EngineConfig::new("Alice", dir_a.clone())
    };
    let cfg_b = EngineConfig {
        device_name: "Bob".into(),
        identity_seed: Some([2u8; 32]),
        connect_endpoints: vec![format!("tcp/127.0.0.1:{port_a}")],
        listen_endpoints: vec![format!("tcp/127.0.0.1:{port_b}")],
        listen_port: port_b,
        disable_multicast: true,
        download_dir: dir_b.clone(),
        auto_accept: true,
        ..EngineConfig::new("Bob", dir_b.clone())
    };

    let (cmd_a, ev_a) = {
        let (c1, c2) = mpsc::channel(64);
        let (e1, e2) = mpsc::channel(256);
        tokio::spawn(Engine::run(cfg_a, c2, e1));
        (c1, e2)
    };
    let (cmd_b, ev_b) = {
        let (c1, c2) = mpsc::channel(64);
        let (e1, e2) = mpsc::channel(256);
        tokio::spawn(Engine::run(cfg_b, c2, e1));
        (c1, e2)
    };
    let (mut ev_b, _ev_a) = (ev_b, ev_a);

    // Bob must discover Alice.
    let alice_id = match collect_until(
        &mut ev_b,
        "Bob discovers Alice",
        |e| matches!(e, EngineEvent::Devices(d) if d.iter().any(|x| x.name=="Alice")),
    )
    .await
    {
        EngineEvent::Devices(d) => d.iter().find(|x| x.name == "Alice").unwrap().id.clone(),
        _ => unreachable!(),
    };

    // 1) Text Alice -> Bob
    cmd_a
        .send(EngineCommand::Send {
            device_id: alice_id.clone(),
            items: vec![ShareItem::Text("你好，茅山！".into())],
        })
        .await
        .unwrap();
    let done = collect_until(&mut ev_b, "Bob receives text", |e| {
        matches!(
            e,
            EngineEvent::Completed {
                kind: maoshan_core::model::ShareKind::Text,
                ..
            }
        )
    })
    .await;
    let EngineEvent::Completed { saved_path, .. } = done else {
        unreachable!()
    };
    assert_eq!(
        std::fs::read_to_string(&saved_path).unwrap(),
        "你好，茅山！"
    );

    // 2) File Alice -> Bob
    let src_dir = tmpdir("src");
    let src_file = src_dir.join("hello.bin");
    let payload: Vec<u8> = (0u32..200_000).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src_file, &payload).unwrap();
    cmd_a
        .send(EngineCommand::Send {
            device_id: alice_id.clone(),
            items: vec![ShareItem::File(src_file.clone())],
        })
        .await
        .unwrap();
    let done = collect_until(&mut ev_b, "Bob receives file", |e| {
        matches!(
            e,
            EngineEvent::Completed {
                kind: maoshan_core::model::ShareKind::File,
                ..
            }
        )
    })
    .await;
    let EngineEvent::Completed { saved_path, .. } = done else {
        unreachable!()
    };
    assert_eq!(std::fs::read(&saved_path).unwrap(), payload);

    // 3) Folder Alice -> Bob (packed as tar, unpacked on Bob)
    let folder = src_dir.join("myfolder");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    std::fs::write(folder.join("sub/note.txt"), b"folder-note").unwrap();
    cmd_a
        .send(EngineCommand::Send {
            device_id: alice_id.clone(),
            items: vec![ShareItem::Folder(folder.clone())],
        })
        .await
        .unwrap();
    let done = collect_until(&mut ev_b, "Bob receives folder", |e| {
        matches!(
            e,
            EngineEvent::Completed {
                kind: maoshan_core::model::ShareKind::Folder,
                ..
            }
        )
    })
    .await;
    let EngineEvent::Completed { saved_path, .. } = done else {
        unreachable!()
    };
    let note = saved_path.join("sub/note.txt");
    assert_eq!(std::fs::read_to_string(&note).unwrap(), "folder-note");

    let _ = cmd_a.send(EngineCommand::Shutdown).await;
    let _ = cmd_b.send(EngineCommand::Shutdown).await;
    let _ = std::fs::remove_dir_all(&dir_a);
    let _ = std::fs::remove_dir_all(&dir_b);
    let _ = std::fs::remove_dir_all(&src_dir);
}
