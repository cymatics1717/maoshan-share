//! Offline screenshot generator for the README: renders the real
//! MainWindow with the Slint testing backend (software renderer) and
//! writes PNGs to `docs/screenshots/`.
//!
//! Run: cargo run --release -p maoshan-desktop --example screenshots

slint::include_modules!();

use std::rc::Rc;

fn register_cjk_font() {
    use slint::fontique_012::fontique;
    let Ok(data) = std::fs::read("/tmp/NotoSansSC-subset.ttf") else {
        return; // fall back to system fonts (macOS finds PingFang)
    };
    let mut collection =
        fontique::Collection::new(fontique::CollectionOptions::default());
    let fonts = collection.register_fonts(
        fontique::Blob::new(std::sync::Arc::new(data)),
        None,
    );
    if !fonts.is_empty() {
        let key =
            fontique::FallbackKey::new(fontique::Script::from_bytes(*b"Hani"), None);
        collection.append_fallbacks(key, fonts.iter().map(|x| x.0));
        let _ = slint::fontique_012::set_shared_collection(collection);
    }
}

fn save_snapshot(ui: &MainWindow, path: &str) {
    let snap = ui
        .window()
        .take_snapshot()
        .expect("take_snapshot failed");
    let (w, h) = (snap.width(), snap.height());
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().expect("png header");
        let bytes: Vec<u8> = snap
            .as_slice()
            .iter()
            .flat_map(|p| [p.r, p.g, p.b, p.a])
            .collect();
        writer.write_image_data(&bytes).expect("png data");
        writer.finish().expect("png finish");
    }
    std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, &out).unwrap();
    println!("wrote {path} ({w}x{h}, {} bytes)", out.len());
}

fn main() {
    register_cjk_font();
    use i_slint_backend_testing::testing_backend::{
        TestingBackend, TestingBackendOptions,
    };
    slint::platform::set_platform(Box::new(TestingBackend::new(
        TestingBackendOptions {
            mock_time: false,
            threading: false,
            renderer_name: Some("software".into()),
        },
    )))
    .expect("set testing platform");

    let ui = MainWindow::new().expect("create window");
    ui.window()
        .set_size(slint::LogicalSize::new(980.0, 640.0));
    ui.set_device_name("Nifty Feistel".into());
    ui.set_device_model("macOS 15.8.5 Sequoia · x86_64".into());
    ui.set_network_summary("4 个网卡地址".into());
    ui.set_fingerprint(
        "e6635267b9e83a3fbe7235d042ca49e5f3852a6a4859ea21af260d0dc07afc0f".into(),
    );
    ui.set_status_text("零配置组网已开启（Zenoh 多播/gossip 自动发现，全部网卡）".into());
    ui.set_download_dir("/Users/you/Downloads/MaoshanShare".into());
    ui.set_router_endpoint("".into());
    ui.set_network_info_lines(
        Rc::new(slint::VecModel::from(vec![
            slint::SharedString::from("系统：macOS 15.8.5 Sequoia · x86_64"),
            slint::SharedString::from("192.168.1.105  →  tcp/192.168.1.105:17447"),
            slint::SharedString::from(
                "2409:8a00:1a5c:4c80::1008  →  tcp/[2409:8a00:1a5c:4c80::1008]:17447",
            ),
            slint::SharedString::from("模式：局域网自动发现"),
        ]))
        .into(),
    );
    ui.set_devices(
        Rc::new(slint::VecModel::from(vec![DeviceItem {
            id: "dev-relaxed".into(),
            name: "Relaxed Darwin".into(),
            initial: "R".into(),
            subtitle: "macOS 15.8.5 Sequoia · x86_64 · 192.168.1.104 · f5dcf9c42b…"
                .into(),
            model: "macOS 15.8.5 Sequoia · x86_64".into(),
            ip: "192.168.1.104".into(),
            fingerprint: "f5dcf9c42b00000000000000000000000000000000000000000000000000".into(),
            reachable_ips: Rc::new(slint::VecModel::from(vec![
                slint::SharedString::from("192.168.1.104"),
                slint::SharedString::from("2409:8a00:1a5c:4c80::1002"),
            ]))
            .into(),
            endpoints: Rc::new(slint::VecModel::from(vec![
                slint::SharedString::from("tcp/192.168.1.104:17447"),
                slint::SharedString::from("tcp/[2409:8a00:1a5c:4c80::1002]:17447"),
            ]))
            .into(),
            via_router: false,
        }]))
        .into(),
    );
    ui.set_selected(
        Rc::new(slint::VecModel::from(vec![SelectedItem {
            label: "文件 · 示例报告.pdf".into(),
            size: "2.3 MB".into(),
        }]))
        .into(),
    );
    ui.set_history(
        Rc::new(slint::VecModel::from(vec![
            HistoryItem {
                direction: "收到".into(),
                peer: "Relaxed Darwin".into(),
                detail: "文件 · 示例报告.pdf".into(),
                meta: "2.3 MB · 12-28 17:02".into(),
            },
            HistoryItem {
                direction: "发送".into(),
                peer: "Relaxed Darwin".into(),
                detail: "文件夹 · 照片备份.tar".into(),
                meta: "5.0 MB · 12-28 16:40".into(),
            },
            HistoryItem {
                direction: "收到".into(),
                peer: "Gallant Dewdney".into(),
                detail: "剪贴板 · maoshan-clipboard.png".into(),
                meta: "48 B · 12-28 16:20".into(),
            },
        ]))
        .into(),
    );
    ui.set_history_expanded(true);

    let base = "docs/screenshots";
    ui.set_tab(0);
    save_snapshot(&ui, &format!("{base}/receive.png"));
    ui.set_tab(1);
    save_snapshot(&ui, &format!("{base}/send.png"));
    ui.set_tab(2);
    save_snapshot(&ui, &format!("{base}/settings.png"));
}
