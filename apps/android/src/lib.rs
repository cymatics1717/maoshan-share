//! Maoshan Share desktop app: Slint UI (LocalSend layout) wired to the
//! Zenoh engine in `maoshan-net` via std<->tokio channel bridges.

// Set from android_main (app internal data path) before run_app;
// config_dir() prefers it so settings/identity live in the sandbox.
static APP_CONFIG_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

slint::include_modules!();

use maoshan_core::model::{ChatMessage, DeviceInfo, ShareInvite, ShareItem, ShareKind};
use maoshan_net::{Engine, EngineCommand, EngineConfig, EngineEvent};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc as tokio_mpsc;

const APP_DIR: &str = "maoshan-share";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Settings {
    device_id: String,
    device_name: String,
    /// true = name is an auto-generated Docker-style alias, rotated on
    /// every startup; false once the user saves their own name.
    #[serde(default)]
    name_auto: bool,
    router_endpoint: String,
    via_router: bool,
    download_dir: String,
}

fn config_dir() -> PathBuf {
    if let Some(p) = APP_CONFIG_DIR.get() {
        return p.clone();
    }
    dirs::config_dir()
        .unwrap_or_else(|| std::env::temp_dir())
        .join(APP_DIR)
}

fn default_download_dir() -> PathBuf {
    if APP_CONFIG_DIR.get().is_some() {
        return config_dir().join("downloads");
    }
    let base = dirs::download_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")));
    base.join("MaoshanShare")
}

/// Legacy auto names (`<hostname>-<4hex>` / `Maoshan-<4hex>`) from before
/// Docker-style aliases: treat them as auto so they rotate too.
fn is_legacy_auto_name(name: &str) -> bool {
    match name.rsplit_once('-') {
        Some((prefix, short)) => {
            short.len() == 4
                && short.chars().all(|c| c.is_ascii_hexdigit())
                && (prefix == "Maoshan"
                    || std::env::var("HOSTNAME")
                        .map(|h| h == prefix)
                        .unwrap_or(false))
        }
        None => false,
    }
}

fn load_settings() -> Settings {
    let dir = config_dir();
    let path = dir.join("settings.json");
    let mut s = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Settings>(&raw).ok())
        .unwrap_or_else(|| Settings {
            device_id: maoshan_core::new_device_id(),
            device_name: maoshan_core::alias::random_alias(),
            name_auto: true,
            router_endpoint: String::new(),
            via_router: false,
            download_dir: default_download_dir().to_string_lossy().into_owned(),
        });
    // Auto alias: rotate a fresh Docker-style name on every startup
    // (unless the user saved their own name, which sets name_auto=false).
    if s.name_auto
        || maoshan_core::alias::is_auto_alias(&s.device_name)
        || is_legacy_auto_name(&s.device_name)
    {
        s.name_auto = true;
        s.device_name = maoshan_core::alias::random_alias();
    }
    // Zero-config injection: MAOSHAN_ROUTER env var (deployments / QR-less
    // onboarding) supplies the optional zenohd uplink without any UI step.
    // `via_router` is derived, never a user toggle: a non-empty router
    // endpoint is always connected as an extra uplink (hybrid peer).
    if let Ok(r) = std::env::var("MAOSHAN_ROUTER") {
        if !r.trim().is_empty() {
            s.router_endpoint = r;
        }
    }
    s.via_router = !s.router_endpoint.trim().is_empty();
    s
}

/// Write text to the system clipboard via the Slint Android platform
/// backend (JNI ClipboardManager); arboard has no Android backend.
fn write_clipboard_text(text: &str) -> Result<(), String> {
    use slint::platform::Platform as _;
    let ctx = slint::private_unstable_api::ensure_context()
        .map_err(|_| "platform unavailable".to_string())?;
    ctx.platform()
        .set_clipboard_text(text, slint::platform::Clipboard::DefaultClipboard);
    Ok(())
}

/// Show a transient platform Toast (Android native popup) for key
/// outcomes: send/copy success and failures. The status-bar text
/// remains the persistent record; the toast is the glanceable one.
fn show_toast(msg: &str) {
    use jni::{
        jni_sig, jni_str,
        objects::{JObject, JValue},
        refs::Global,
        JavaVM,
    };
    let Some(app) = ANDROID_APP.get() else {
        eprintln!("[maoshan-toast] no android app");
        return;
    };
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut jni::sys::JavaVM) };
    let msg = msg.to_string();
    let r = vm.attach_current_thread::<_, _, jni::errors::Error>(|env| {
        let raw = app.activity_as_ptr() as jni::sys::jobject;
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
        let loader = env
            .call_method(
                activity.as_ref(),
                jni_str!("getClassLoader"),
                jni_sig!("()Ljava/lang/ClassLoader;"),
                &[],
            )?
            .l()?;
        let class_name = env.new_string("org.maoshan.share.ToastHelper")?;
        let cls_obj = env
            .call_method(
                &loader,
                jni_str!("loadClass"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                &[JValue::Object(&class_name)],
            )?
            .l()?;
        let cls = unsafe { jni::objects::JClass::from_raw(env, cls_obj.into_raw()) };
        let text = env.new_string(&msg)?;
        env.call_static_method(
            &cls,
            jni_str!("showText"),
            jni_sig!("(Landroid/content/Context;Ljava/lang/String;)V"),
            &[
                JValue::Object(activity.as_ref()),
                JValue::Object(&text),
            ],
        )?;
        Ok(())
    });
    if let Err(e) = r {
        eprintln!("[maoshan-toast] failed for {msg:?}: {e}");
    }
}

fn read_clipboard_text() -> Result<Option<String>, String> {
    use slint::platform::Platform as _;
    let ctx = slint::private_unstable_api::ensure_context()
        .map_err(|_| "platform unavailable".to_string())?;
    Ok(ctx
        .platform()
        .clipboard_text(slint::platform::Clipboard::DefaultClipboard))
}

/// Launch PickerActivity (SAF file/folder/dir picker or screenshot)
/// via JNI on the NativeActivity instance. The activity copies picks
/// into the cache dir and writes picked_result.json; start_picker
/// polls for that file.
fn launch_picker_jni(mode: &str) -> Result<(), String> {
    use jni::{
        objects::{JObject, JValue},
        refs::Global,
        JavaVM,
    };
    let app = ANDROID_APP
        .get()
        .ok_or_else(|| "app not ready".to_string())?;
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut jni::sys::JavaVM) };
    let mode = mode.to_string();
    vm.attach_current_thread::<_, _, jni::errors::Error>(|env| {
        let raw = app.activity_as_ptr() as jni::sys::jobject;
        let activity = unsafe { env.as_cast_raw::<Global<JObject>>(&raw)? };
        let loader = env
            .call_method(
                activity.as_ref(),
                jni::jni_str!("getClassLoader"),
                jni::jni_sig!("()Ljava/lang/ClassLoader;"),
                &[],
            )?
            .l()?;
        let class_name = env.new_string("org.maoshan.share.PickerActivity")?;
        let cls = env
            .call_method(
                &loader,
                jni::jni_str!("loadClass"),
                jni::jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
                &[JValue::Object(&class_name)],
            )?
            .l()?;
        let intent_class = env.find_class(jni::jni_str!("android/content/Intent"))?;
        let intent = env.new_object(
            &intent_class,
            jni::jni_sig!("(Landroid/content/Context;Ljava/lang/Class;)V"),
            &[JValue::Object(activity.as_ref()), JValue::Object(&cls)],
        )?;
        let key = env.new_string("mode")?;
        let val = env.new_string(&mode)?;
        env.call_method(
            &intent,
            jni::jni_str!("putExtra"),
            jni::jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;"),
            &[JValue::Object(&key), JValue::Object(&val)],
        )?;
        env.call_method(
            activity.as_ref(),
            jni::jni_str!("startActivity"),
            jni::jni_sig!("(Landroid/content/Intent;)V"),
            &[JValue::Object(&intent)],
        )?;
        Ok(())
    })
    .map_err(|e| e.to_string())
}

fn picker_result_path() -> PathBuf {
    config_dir().join("picked_result.json")
}

fn handle_picker_result(ui: &MainWindow, selected: &Arc<Mutex<Vec<ShareItem>>>, raw: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) else {
        ui.set_status_text("选择结果解析失败".into());
        show_toast("选择结果解析失败");
        return;
    };
    let mode = v["mode"].as_str().unwrap_or("");
    match mode {
        "files" | "screenshot" => {
            let mut items = selected.lock().unwrap();
            let mut added = 0usize;
            if let Some(arr) = v["items"].as_array() {
                for it in arr {
                    if let Some(p) = it["path"].as_str() {
                        let pb = PathBuf::from(p);
                        if pb.exists() {
                            items.push(ShareItem::File(pb));
                            added += 1;
                        }
                    }
                }
            }
            refresh_selected_model(ui, &items);
            let msg = if mode == "screenshot" {
                "截屏已加入待发送".to_string()
            } else {
                format!("已添加 {added} 个文件到待发送")
            };
            ui.set_status_text(msg.clone().into());
            show_toast(&msg);
        }
        "folder" => {
            let mut items = selected.lock().unwrap();
            let mut name = String::new();
            if let Some(arr) = v["items"].as_array() {
                if let Some(first) = arr.first() {
                    if let Some(p) = first["path"].as_str() {
                        let pb = PathBuf::from(p);
                        if pb.exists() {
                            name = first["name"].as_str().unwrap_or("文件夹").to_string();
                            items.push(ShareItem::Folder(pb));
                        }
                    }
                }
            }
            refresh_selected_model(ui, &items);
            ui.set_status_text(format!("已添加文件夹「{name}」到待发送").into());
            show_toast(&format!("已添加文件夹「{name}」到待发送"));
        }
        "dir" => {
            if let Some(p) = v["path"].as_str() {
                ui.set_download_dir(p.into());
                ui.set_status_text("下载目录已选择，保存设置并重启后生效".into());
                show_toast("下载目录已选择，保存设置并重启后生效");
            }
        }
        "cancelled" => {
            let msg = v["message"].as_str().unwrap_or("已取消选择").to_string();
            ui.set_status_text(msg.clone().into());
            show_toast(&msg);
        }
        "error" => {
            let msg = format!("操作失败：{}", v["message"].as_str().unwrap_or("未知错误"));
            ui.set_status_text(msg.clone().into());
            show_toast(&msg);
        }
        _ => {
            ui.set_status_text("选择结果解析失败".into());
            show_toast("选择结果解析失败");
        }
    }
}

fn start_picker(
    timer: &std::rc::Rc<slint::Timer>,
    ui: &MainWindow,
    selected: &Arc<Mutex<Vec<ShareItem>>>,
    mode: &str,
) {
    let _ = std::fs::remove_file(picker_result_path());
    match launch_picker_jni(mode) {
        Ok(()) => {
            ui.set_status_text(
                match mode {
                    "files" => "正在选择文件…",
                    "folder" | "dir" => "正在选择文件夹…",
                    "screenshot" => "正在截屏…",
                    _ => "正在选择…",
                }
                .into(),
            );
            let weak = ui.as_weak();
            let selected = selected.clone();
            let timer_c = timer.clone();
            timer.start(
                slint::TimerMode::Repeated,
                std::time::Duration::from_millis(300),
                move || {
                    let Some(ui_) = weak.upgrade() else {
                        timer_c.stop();
                        return;
                    };
                    let Ok(raw) = std::fs::read_to_string(picker_result_path()) else {
                        return;
                    };
                    let _ = std::fs::remove_file(picker_result_path());
                    timer_c.stop();
                    handle_picker_result(&ui_, &selected, &raw);
                },
            );
        }
        Err(e) => {
            ui.set_status_text(format!("无法打开选择器：{e}").into());
            show_toast(&format!("无法打开选择器：{e}"));
        }
    }
}

/// Append a diagnostic line to `<config>/clipboard.log` (bounded size).
/// Used to trace the clipboard send/receive path end to end.
fn clip_log(msg: &str) {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("clipboard.log");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 65_536 {
            let _ = std::fs::remove_file(&path);
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| {
            use std::io::Write;
            writeln!(f, "[{secs}] {msg}")
        });
}

/// One persisted transfer-history record shown on the Receive page.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HistoryEntry {
    time: String,
    direction: String, // 收到 / 发送
    peer: String,
    detail: String, // e.g. 文件 · name.txt
    size: u64,
    path: String,
}

fn load_history() -> Vec<HistoryEntry> {
    let path = config_dir().join("transfer-history.json");
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<HistoryEntry>>(&raw).ok())
        .unwrap_or_default()
}

fn save_history(entries: &[HistoryEntry]) {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(
        dir.join("transfer-history.json"),
        serde_json::to_string_pretty(entries).unwrap_or_default(),
    );
}

fn load_chat_history() -> Vec<ChatMessage> {
    let path = config_dir().join("chat-history.json");
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_chat_history(msgs: &[ChatMessage]) {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let keep_from = msgs.len().saturating_sub(2000);
    let _ = std::fs::write(
        dir.join("chat-history.json"),
        serde_json::to_string(&msgs[keep_from..]).unwrap_or_default(),
    );
}

fn refresh_chat_peers(ui: &MainWindow, devices: &[DeviceInfo]) {
    let mut peers: Vec<ChatPeer> = vec![ChatPeer {
        id: "__group__".into(),
        name: "全部设备".into(),
    }];
    for d in devices {
        peers.push(ChatPeer {
            id: d.id.clone().into(),
            name: d.name.clone().into(),
        });
    }
    ui.set_chat_peers(Rc::new(slint::VecModel::from(peers)).into());
}

fn refresh_chat_messages(ui: &MainWindow, msgs: &[ChatMessage], own_id: &str, target: &str) {
    let rows: Vec<ChatItem> = msgs
        .iter()
        .filter(|m| {
            if target == "__group__" {
                m.group.is_some()
            } else {
                m.to_id.as_deref() == Some(target)
            }
        })
        .map(|m| ChatItem {
            text: m.text.clone().into(),
            mine: m.from_id == own_id,
            sender: m.from_name.clone().into(),
            time: chrono::DateTime::from_timestamp_millis(m.ts_ms)
                .map(|t| {
                    t.with_timezone(&chrono::Local)
                        .format("%H:%M")
                        .to_string()
                })
                .unwrap_or_default()
                .into(),
        })
        .collect();
    ui.set_chat_messages(Rc::new(slint::VecModel::from(rows)).into());
}

fn refresh_history_model(ui: &MainWindow, entries: &[HistoryEntry]) {
    let rows: Vec<HistoryItem> = entries
        .iter()
        .map(|e| HistoryItem {
            direction: e.direction.clone().into(),
            peer: e.peer.clone().into(),
            detail: e.detail.clone().into(),
            meta: format!("{} · {}", fmt_bytes(e.size), e.time).into(),
        })
        .collect();
    ui.set_history(Rc::new(slint::VecModel::from(rows)).into());
}

fn push_history(state: &Arc<Mutex<Vec<HistoryEntry>>>, entry: HistoryEntry) {
    let mut entries = state.lock().unwrap();
    entries.insert(0, entry);
    entries.truncate(50);
    save_history(&entries);
}

fn save_settings(s: &Settings) {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(
        dir.join("settings.json"),
        serde_json::to_string_pretty(s).unwrap_or_default(),
    );
}

fn fmt_eta_secs(s: u64) -> String {
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn fmt_bytes(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    } else {
        format!("{:.2} GB", n as f64 / 1024.0 / 1024.0 / 1024.0)
    }
}

/// Reveal a saved file/folder in the platform file manager (best-effort).
fn reveal_in_file_manager(path: &PathBuf) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open")
        .args(["-R", &path.to_string_lossy()])
        .spawn();
    #[cfg(target_os = "linux")]
    {
        let dir = if path.is_dir() {
            path.clone()
        } else {
            path.parent().map(|p| p.to_path_buf()).unwrap_or_default()
        };
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("explorer")
        .args(["/select,", &path.to_string_lossy()])
        .spawn();
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let _ = path;
}

fn short_fp(fp: &str) -> String {
    if fp.len() > 10 {
        format!("{}…", &fp[..10])
    } else {
        fp.to_string()
    }
}

/// Add dropped file/folder paths to the send list, switch to Send tab.
fn add_dropped_paths(ui: &MainWindow, selected: &Arc<Mutex<Vec<ShareItem>>>, paths: Vec<PathBuf>) {
    let mut added = 0usize;
    {
        let mut items = selected.lock().unwrap();
        for p in paths {
            let exists = items.iter().any(|it| match it {
                ShareItem::File(x) | ShareItem::Folder(x) => x == &p,
                _ => false,
            });
            if exists || !p.exists() {
                continue;
            }
            if p.is_dir() {
                items.push(ShareItem::Folder(p));
            } else {
                items.push(ShareItem::File(p));
            }
            added += 1;
        }
        refresh_selected_model(ui, &items);
    }
    if added > 0 {
        ui.set_tab(1); // auto-switch to Send page
        ui.set_status_text(format!("已拖放添加 {added} 项到发送列表").into());
    }
}

/// Dynamic status-bar hint: on the Send page with nothing selected, show
/// the "pick something first" reminder (unless a meaningful status such
/// as a transfer result/failure is currently displayed).
fn maybe_set_send_hint(ui: &MainWindow, selected_count: usize) {
    if ui.get_tab() != 1 || selected_count > 0 {
        return;
    }
    let cur = ui.get_status_text().to_string();
    let passive = cur.is_empty()
        || cur == "正在启动…"
        || cur == "已开启接收"
        || cur == "已暂停接收"
        || cur == "先选择文件 / 文件夹 / 文本，再点击设备发送"
        || cur.starts_with("零配置组网已开启")
        || cur.starts_with("开箱即用模式");
    if passive {
        ui.set_status_text("先选择文件 / 文件夹 / 文本，再点击设备发送".into());
    }
}

fn refresh_selected_model(ui: &MainWindow, items: &[ShareItem]) {
    let rows: Vec<SelectedItem> = items
        .iter()
        .map(|it| SelectedItem {
            label: format!("{} · {}", it.kind().label(), it.display_name()).into(),
            size: fmt_bytes(it.approx_bytes()).into(),
        })
        .collect();
    ui.set_selected(Rc::new(slint::VecModel::from(rows)).into());
}

fn invite_for(local: &DeviceInfo, router: &str) -> ShareInvite {
    // Prefer the configured zenohd uplink; fall back to the first direct
    // (NIC) listen endpoint — the receiving side joins either way.
    let router_field = if !router.trim().is_empty() {
        Some(router.trim().to_string())
    } else {
        local.endpoints.first().map(|ep| {
            ep.replacen("tcp/", "tcp://", 1)
                .replacen("tls/", "tls://", 1)
        })
    };
    ShareInvite {
        router: router_field,
        device_id: Some(local.id.clone()),
        fingerprint: Some(local.fingerprint.clone()),
    }
}

fn qr_image_for(text: &str) -> Option<slint::Image> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let colors = code.to_colors();
    let w = code.width();
    let scale: u32 = 10;
    let size = w as u32 * scale;
    let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(size, size);
    let slice = buf.make_mut_slice();
    for y in 0..w {
        for x in 0..w {
            let dark = colors[y * w + x] == qrcode::types::Color::Dark;
            let px = if dark {
                slint::Rgb8Pixel {
                    r: 17,
                    g: 24,
                    b: 39,
                }
            } else {
                slint::Rgb8Pixel {
                    r: 255,
                    g: 255,
                    b: 255,
                }
            };
            for dy in 0..scale {
                for dx in 0..scale {
                    let idx = ((y as u32 * scale + dy) * size + (x as u32 * scale + dx)) as usize;
                    slice[idx] = px;
                }
            }
        }
    }
    Some(slint::Image::from_rgb8(buf))
}

static ANDROID_APP: std::sync::OnceLock<slint::android::AndroidApp> = std::sync::OnceLock::new();

#[unsafe(no_mangle)]
fn android_main(app: slint::android::AndroidApp) {
    let _ = ANDROID_APP.set(app.clone());
    if let Some(p) = app.internal_data_path() {
        let _ = APP_CONFIG_DIR.set(p.join(APP_DIR));
    }
    slint::android::init(app).unwrap();
    run_app();
}

fn run_app() {
    let settings = load_settings();
    let _ = save_settings(&settings);
    let download_dir = PathBuf::from(&settings.download_dir);
    let _ = std::fs::create_dir_all(&download_dir);

    // ---- engine channels ----
    let (tokio_cmd_tx, tokio_cmd_rx) = tokio_mpsc::channel::<EngineCommand>(64);
    let (tokio_ev_tx, tokio_ev_rx) = tokio_mpsc::channel::<EngineEvent>(256);
    let (std_cmd_tx, std_cmd_rx) = std::sync::mpsc::channel::<EngineCommand>();

    let router = if !settings.router_endpoint.trim().is_empty() {
        Some(settings.router_endpoint.clone())
    } else {
        None
    };
    let engine_config = EngineConfig {
        device_id: settings.device_id.clone(),
        identity_path: Some(config_dir().join("identity.key")),
        router_endpoint: router,
        ..EngineConfig::new(settings.device_name.clone(), download_dir.clone())
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.spawn(Engine::run(engine_config, tokio_cmd_rx, tokio_ev_tx));
    // command bridge: UI thread -> tokio engine
    {
        let tx = tokio_cmd_tx.clone();
        std::thread::spawn(move || {
            while let Ok(cmd) = std_cmd_rx.recv() {
                if tx.blocking_send(cmd).is_err() {
                    break;
                }
            }
        });
    }

    let ui = match MainWindow::new() {
        Ok(ui) => ui,
        Err(e) => {
            eprintln!("create window failed: {e}");
            std::process::exit(1);
        }
    };
    // Copy-on-select for SelectableText card texts: Slint's selection
    // clipboard is a silent no-op on Windows/macOS, so mirror the
    // selection into the system clipboard (debounced while dragging).
    {
        let generation = Arc::new(AtomicU64::new(0));
        ui.global::<AutoCopy>().on_selection_changed(move |text, anchor, cursor| {
            let Ok(anchor) = usize::try_from(anchor) else { return };
            let Ok(cursor) = usize::try_from(cursor) else { return };
            let (lo, hi) = (anchor.min(cursor), anchor.max(cursor));
            if lo == hi {
                return;
            }
            let Some(selected) = text.get(lo..hi).map(|s| s.to_string()) else {
                return;
            };
            let gen = generation.fetch_add(1, Ordering::SeqCst) + 1;
            let generation = generation.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(120));
                if generation.load(Ordering::SeqCst) != gen {
                    return; // superseded by a newer selection position
                }
                // Android: arboard has no backend here; native
                // Ctrl/Cmd+C via the Slint backend still works.
                let _ = selected;
            });
        });
    }
    ui.set_device_name(settings.device_name.clone().into());
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    ui.set_router_endpoint(settings.router_endpoint.clone().into());
    ui.set_download_dir(settings.download_dir.clone().into());

    let selected: Arc<Mutex<Vec<ShareItem>>> = Arc::new(Mutex::new(Vec::new()));
    let picker_timer = std::rc::Rc::new(slint::Timer::default());
    // Safety net: if the NativeActivity is recreated mid-flow (e.g.
    // MediaProjection), the in-flight poll timer dies with the old UI.
    // Poll briefly at startup for an orphaned result file.
    let startup_timer = std::rc::Rc::new(slint::Timer::default());
    {
        let weak = ui.as_weak();
        let selected_start = selected.clone();
        let timer_c = startup_timer.clone();
        let ticks = std::rc::Rc::new(std::cell::Cell::new(0u32));
        startup_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(300),
            move || {
                let n = ticks.get() + 1;
                ticks.set(n);
                if n > 400 {
                    timer_c.stop();
                    return;
                }
                let Some(ui_) = weak.upgrade() else {
                    timer_c.stop();
                    return;
                };
                let Ok(raw) = std::fs::read_to_string(picker_result_path()) else {
                    return;
                };
                let _ = std::fs::remove_file(picker_result_path());
                timer_c.stop();
                handle_picker_result(&ui_, &selected_start, &raw);
            },
        );
    }
    let pending_tid: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let success_path: Arc<Mutex<PathBuf>> = Arc::new(Mutex::new(PathBuf::new()));
    let history_state: Arc<Mutex<Vec<HistoryEntry>>> = Arc::new(Mutex::new(load_history()));
    refresh_history_model(&ui, &history_state.lock().unwrap());
    let chat_state: Arc<Mutex<Vec<ChatMessage>>> = Arc::new(Mutex::new(load_chat_history()));
    refresh_chat_peers(&ui, &[]);
    refresh_chat_messages(
        &ui,
        &chat_state.lock().unwrap(),
        &settings.device_id,
        "__group__",
    );
    let local_device: Arc<Mutex<Option<DeviceInfo>>> = Arc::new(Mutex::new(None));
    let devices_state: Arc<Mutex<Vec<DeviceInfo>>> = Arc::new(Mutex::new(Vec::new()));
    let invite_text: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let settings_state: Arc<Mutex<Settings>> = Arc::new(Mutex::new(settings.clone()));
    let local_seen = Arc::new(AtomicBool::new(false));

    // ---- engine events -> UI ----
    {
        let weak = ui.as_weak();
        let selected_ev = selected.clone();
        let pending_ev = pending_tid.clone();
        let success_path_ev = success_path.clone();
        let history_ev = history_state.clone();
        let local_ev = local_device.clone();
        let chat_ev = chat_state.clone();
        let own_id_ev = settings.device_id.clone();
        let devices_ev = devices_state.clone();
        let invite_ev = invite_text.clone();
        let settings_ev = settings_state.clone();
        let seen_ev = local_seen.clone();
        let mut ev_rx = tokio_ev_rx;
        std::thread::spawn(move || {
            while let Some(ev) = ev_rx.blocking_recv() {
                let weak = weak.clone();
                let selected_ev = selected_ev.clone();
                let pending_ev = pending_ev.clone();
                let success_path_ev = success_path_ev.clone();
                let history_ev = history_ev.clone();
                let local_ev = local_ev.clone();
                let chat_ev = chat_ev.clone();
                let own_id_ev = own_id_ev.clone();
                let devices_ev = devices_ev.clone();
                let invite_ev = invite_ev.clone();
                let settings_ev = settings_ev.clone();
                let seen_ev = seen_ev.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(ui) = weak.upgrade() else {
                        return;
                    };
                    match ev {
                        EngineEvent::Status(s) => ui.set_status_text(s.into()),
                        EngineEvent::LocalDevice(d) => {
                            ui.set_device_model(d.model.clone().into());
                            ui.set_fingerprint(d.fingerprint.clone().into());
                            ui.set_local_endpoints(d.endpoints.join(", ").into());
                            // Network-info card lines (collapsed by default).
                            let mut lines: Vec<String> = Vec::new();
                            if d.via_router {
                                for ip in &d.ips {
                                    lines.push(ip.clone());
                                }
                                if let Some(ep) = d.endpoints.first() {
                                    lines.push(format!("zenohd 路由：{ep}"));
                                    ui.set_network_summary(
                                        format!("zenohd 路由 · {ep}").into(),
                                    );
                                } else {
                                    ui.set_network_summary("zenohd 路由".into());
                                }
                            } else {
                                for (ip, ep) in d.ips.iter().zip(d.endpoints.iter()) {
                                    lines.push(format!("{ip}  →  {ep}"));
                                }
                                for ip in d.ips.iter().skip(d.endpoints.len()) {
                                    lines.push(ip.clone());
                                }
                                for ep in d.endpoints.iter().skip(d.ips.len()) {
                                    lines.push(ep.clone());
                                }
                                ui.set_network_summary(
                                    format!("{} 个网卡地址", d.ips.len()).into(),
                                );
                            }
                            if lines.is_empty() {
                                lines.push("无可用网卡地址".into());
                            }
                            lines.insert(0, format!("系统：{}", d.model));
                            lines.push(format!(
                                "模式：{}",
                                if d.via_router {
                                    "路由组网"
                                } else {
                                    "局域网自动发现"
                                }
                            ));
                            let line_rows: Vec<slint::SharedString> =
                                lines.into_iter().map(Into::into).collect();
                            ui.set_network_info_lines(
                                Rc::new(slint::VecModel::from(line_rows)).into(),
                            );
                            let st = settings_ev.lock().unwrap().clone();
                            let inv = invite_for(&d, &st.router_endpoint);
                            let url = inv.to_url();
                            *invite_ev.lock().unwrap() = url.clone();
                            ui.set_invite_text(url.clone().into());
                            if let Some(img) = qr_image_for(&url) {
                                ui.set_qr_image(img);
                            }
                            if !seen_ev.swap(true, Ordering::SeqCst) {
                                ui.set_device_name(d.name.clone().into());
                            }
                            *local_ev.lock().unwrap() = Some(d);
                        }
                        EngineEvent::Devices(list) => {
                            *devices_ev.lock().unwrap() = list.clone();
                            refresh_chat_peers(&ui, &list);
                            // Show an IP this device can actually reach the
                            // peer on (same-subnet lane / router / global
                            // IPv6), not the first announced address, which
                            // is often a virtual-adapter or CGNAT address.
                            let local_ips: Vec<std::net::IpAddr> = local_ev
                                .lock()
                                .unwrap()
                                .as_ref()
                                .map(|d| {
                                    d.ips
                                        .iter()
                                        .filter_map(|s| s.parse().ok())
                                        .collect()
                                })
                                .unwrap_or_default();
                            let rows: Vec<DeviceItem> = list
                                .iter()
                                .map(|d| {
                                    let ip = maoshan_net::display_ip(&local_ips, d);
                                    // Show every reachable address when
                                    // the peer has several (e.g. Wi-Fi +
                                    // Ethernet on our LAN); expanding
                                    // the card shows the unelided list.
                                    let reachable =
                                        maoshan_net::reachable_ips(&local_ips, d);
                                    let ip_display = if reachable.is_empty() {
                                        ip.clone()
                                    } else {
                                        reachable
                                            .iter()
                                            .map(|i| i.to_string())
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    };
                                    // Expanded-card sections (settings-page
                                    // card style); fall back to the single
                                    // display IP for router-attached peers.
                                    let reachable_ips: Vec<slint::SharedString> =
                                        if reachable.is_empty() {
                                            vec![ip.clone().into()]
                                        } else {
                                            reachable
                                                .iter()
                                                .map(|i| i.to_string().into())
                                                .collect()
                                        };
                                    let endpoints: Vec<slint::SharedString> =
                                        d.endpoints.iter().cloned().map(Into::into).collect();
                                    DeviceItem {
                                        id: d.id.clone().into(),
                                        name: d.name.clone().into(),
                                        initial: d
                                            .name
                                            .chars()
                                            .next()
                                            .map(|c| c.to_string())
                                            .unwrap_or_else(|| "?".into())
                                            .into(),
                                        subtitle: format!(
                                            "{}  ·  {}  ·  {}",
                                            d.model,
                                            ip_display,
                                            short_fp(&d.fingerprint)
                                        )
                                        .into(),
                                        model: d.model.clone().into(),
                                        ip: ip.into(),
                                        fingerprint: d.fingerprint.clone().into(),
                                        version: d.version.clone().into(),
                                        reachable_ips: Rc::new(slint::VecModel::from(
                                            reachable_ips,
                                        ))
                                        .into(),
                                        endpoints: Rc::new(slint::VecModel::from(endpoints))
                                            .into(),
                                        via_router: d.via_router,
                                    }
                                })
                                .collect();
                            ui.set_devices(Rc::new(slint::VecModel::from(rows)).into());
                        }
                        EngineEvent::Incoming {
                            tid,
                            from_name,
                            kind,
                            display_name,
                            total_bytes,
                            ..
                        } => {
                            clip_log(&format!(
                                "incoming shown tid={tid} from={from_name} kind={kind:?} file={display_name}"
                            ));
                            *pending_ev.lock().unwrap() = Some(tid);
                            ui.set_incoming_from(format!("{from_name}（{}）", kind.label()).into());
                            ui.set_incoming_desc(
                                format!("「{display_name}」· {}", fmt_bytes(total_bytes)).into(),
                            );
                            ui.set_show_incoming(true);
                        }
                        EngineEvent::Progress {
                            tid,
                            label,
                            done_chunks,
                            total_chunks,
                            done_bytes,
                            total_bytes,
                            speed_bps,
                            eta_secs,
                        } => {
                            ui.set_transfer_active(true);
                            ui.set_transfer_label(label.into());
                            ui.set_transfer_tid(tid.into());
                            ui.set_progress(if total_bytes > 0 {
                                done_bytes as f32 / total_bytes as f32
                            } else if total_chunks > 0 {
                                done_chunks as f32 / total_chunks as f32
                            } else {
                                0.0
                            });
                            let pct = if total_bytes > 0 {
                                done_bytes as f64 * 100.0 / total_bytes as f64
                            } else {
                                0.0
                            };
                            let detail = if speed_bps > 0 {
                                format!(
                                    "{pct:.0}% · {} / {} · {}/s · 剩余 {}",
                                    fmt_bytes(done_bytes),
                                    fmt_bytes(total_bytes),
                                    fmt_bytes(speed_bps),
                                    fmt_eta_secs(eta_secs)
                                )
                            } else {
                                format!(
                                    "{pct:.0}% · {} / {}",
                                    fmt_bytes(done_bytes),
                                    fmt_bytes(total_bytes)
                                )
                            };
                            ui.set_transfer_detail(detail.into());
                        }
                        EngineEvent::Completed {
                            kind,
                            saved_path,
                            from_name,
                            display_name,
                            total_bytes,
                            ..
                        } => {
                            ui.set_transfer_active(false);
                            ui.set_progress(1.0);
                            let mut status = format!(
                                "收到来自 {from_name} 的{}：{}",
                                kind.label(),
                                saved_path.display()
                            );
                            match kind {
                                ShareKind::Clipboard => {
                                    // Directly put the received content on
                                    // the system clipboard.
                                    match std::fs::read(&saved_path)
                                        .map_err(|e| e.to_string())
                                        .and_then(|bytes| {
                                            if display_name.to_lowercase().ends_with(".png") {
                                                // Platform clipboard is text-only;
                                                // the PNG stays in the download dir.
                                                Ok(())
                                            } else {
                                                let text =
                                                    String::from_utf8(bytes).map_err(|e| e.to_string())?;
                                                write_clipboard_text(&text)
                                            }
                                        }) {
                                        Ok(()) => {
                                            clip_log(&format!(
                                                "receive_clipboard set ok path={}",
                                                saved_path.display()
                                            ));
                                            status.push_str(if display_name.to_lowercase().ends_with(".png") { "（图片已保存到下载目录）" } else { "（已复制到系统剪贴板）" })
                                        }
                                        Err(e) => {
                                            clip_log(&format!(
                                                "receive_clipboard err: {e} path={}",
                                                saved_path.display()
                                            ));
                                            status.push_str(&format!("（复制剪贴板失败: {e}）"))
                                        }
                                    }
                                }
                                ShareKind::File | ShareKind::Folder => {
                                    // Directly reveal the saved item in the
                                    // platform file manager.
                                    reveal_in_file_manager(&saved_path);
                                }
                                ShareKind::Text => {}
                            }
                            // Auto-expand the history table on completion.
                            ui.set_history_expanded(true);
                            clip_log(&format!(
                                "completed kind={kind:?} bytes={total_bytes} path={}",
                                saved_path.display()
                            ));
                            push_history(
                                &history_ev,
                                HistoryEntry {
                                    time: chrono::Local::now().format("%m-%d %H:%M").to_string(),
                                    direction: "收到".into(),
                                    peer: from_name.clone(),
                                    detail: format!("{} · {}", kind.label(), display_name),
                                    size: total_bytes,
                                    path: saved_path.display().to_string(),
                                },
                            );
                            refresh_history_model(&ui, &history_ev.lock().unwrap());
                            // Success popup; closing it resets this
                            // transfer's UI session (progress/state).
                            *success_path_ev.lock().unwrap() = saved_path.clone();
                            ui.set_success_from(
                                format!("{} 发送的{}", from_name, kind.label()).into(),
                            );
                            ui.set_success_desc(
                                if kind == ShareKind::Clipboard {
                                    "内容已复制到系统剪贴板".to_string()
                                } else {
                                    saved_path.display().to_string()
                                }
                                .into(),
                            );
                            ui.set_show_success(true);
                            ui.set_status_text(status.into());
                            let _ = selected_ev;
                        }
                        EngineEvent::Sent {
                            display_name,
                            to_name,
                            kind,
                            total_bytes,
                            source_path,
                            ..
                        } => {
                            ui.set_transfer_active(false);
                            ui.set_status_text(
                                format!("已发送{}「{display_name}」给 {to_name}", kind.label())
                                    .into(),
                            );
                            show_toast(&format!("已发送「{display_name}」"));
                            // Auto-expand the history table on completion.
                            ui.set_history_expanded(true);
                            push_history(
                                &history_ev,
                                HistoryEntry {
                                    time: chrono::Local::now().format("%m-%d %H:%M").to_string(),
                                    direction: "发送".into(),
                                    peer: to_name.clone(),
                                    detail: format!("{} · {}", kind.label(), display_name),
                                    size: total_bytes,
                                    path: source_path.display().to_string(),
                                },
                            );
                            refresh_history_model(&ui, &history_ev.lock().unwrap());
                            // Sender-side success popup (same overlay;
                            // auto-dismisses, closing resets UI session).
                            *success_path_ev.lock().unwrap() = source_path.clone();
                            ui.set_success_from(format!("已发送给 {to_name}").into());
                            ui.set_success_desc(
                                if source_path.as_os_str().is_empty() {
                                    format!("{} · {}", kind.label(), display_name)
                                } else {
                                    source_path.display().to_string()
                                }
                                .into(),
                            );
                            ui.set_show_success(true);
                        }
                        EngineEvent::Chat(msg) => {
                            let mut st = chat_ev.lock().unwrap();
                            if !st.iter().any(|m| m.id == msg.id) {
                                st.push(msg);
                                save_chat_history(&st);
                            }
                            let target = ui.get_chat_target().to_string();
                            refresh_chat_messages(&ui, &st, &own_id_ev, &target);
                        }
                        EngineEvent::Failed { message, .. } => {
                            clip_log(&format!("transfer failed: {message}"));
                            ui.set_transfer_active(false);
                            ui.set_progress(0.0);
                            ui.set_status_text(format!("失败：{message}").into());
                            show_toast(&format!("失败：{message}"));
                        }
                    }
                });
            }
        });
    }

    // ---- UI callbacks ----
    {
        let weak = ui.as_weak();
        let tx = std_cmd_tx.clone();
        ui.on_toggle_accepting(move || {
            let Some(ui) = weak.upgrade() else { return };
            let v = !ui.get_accepting();
            ui.set_accepting(v);
            let _ = tx.send(EngineCommand::SetAccepting(v));
        });
    }
    {
        let weak = ui.as_weak();
        let selected = selected.clone();
        let timer = picker_timer.clone();
        ui.on_pick_files(move || {
            let Some(ui_) = weak.upgrade() else { return };
            start_picker(&timer, &ui_, &selected, "files");
        });
    }
    {
        let weak = ui.as_weak();
        let selected = selected.clone();
        let timer = picker_timer.clone();
        ui.on_pick_folder(move || {
            let Some(ui_) = weak.upgrade() else { return };
            start_picker(&timer, &ui_, &selected, "folder");
        });
    }
    {
        let weak = ui.as_weak();
        let selected = selected.clone();
        let timer = picker_timer.clone();
        ui.on_screenshot(move || {
            let Some(ui_) = weak.upgrade() else { return };
            start_picker(&timer, &ui_, &selected, "screenshot");
        });
    }
    {
        let weak = ui.as_weak();
        let selected = selected.clone();
        ui.on_pick_clipboard(move || {
            let Some(ui_) = weak.upgrade() else { return };
            match read_clipboard_text() {
                Ok(Some(text)) if !text.trim().is_empty() => {
                    clip_log(&format!("pick_clipboard ok len={}", text.len()));
                    let mut items = selected.lock().unwrap();
                    items.push(ShareItem::Clipboard(text.clone()));
                    refresh_selected_model(&ui_, &items);
                    ui_.set_status_text(format!("已添加剪贴板内容（{} 字节）", text.len()).into());
                    show_toast(&format!("已添加剪贴板内容（{} 字节）", text.len()));
                }
                Ok(_) => {
                    clip_log("pick_clipboard empty");
                    ui_.set_status_text("剪贴板为空（图片剪贴板暂不支持）".into());
                    show_toast("剪贴板为空（图片剪贴板暂不支持）")
                }
                Err(e) => {
                    clip_log(&format!("pick_clipboard err: {e}"));
                    ui_.set_status_text(format!("读取剪贴板失败：{e}").into());
                    show_toast(&format!("读取剪贴板失败：{e}"))
                }
            }
        });
    }
    {
        let weak = ui.as_weak();
        let selected = selected.clone();
        ui.on_add_text(move || {
            let Some(ui_) = weak.upgrade() else { return };
            let text = ui_.get_text_input().to_string();
            if text.trim().is_empty() {
                return;
            }
            let mut items = selected.lock().unwrap();
            items.push(ShareItem::Text(text));
            refresh_selected_model(&ui_, &items);
            ui_.set_text_input("".into());
        });
    }
    {
        let weak = ui.as_weak();
        let selected = selected.clone();
        ui.on_remove_item(move |idx| {
            let Some(ui_) = weak.upgrade() else { return };
            let mut items = selected.lock().unwrap();
            if (idx as usize) < items.len() {
                items.remove(idx as usize);
            }
            refresh_selected_model(&ui_, &items);
            maybe_set_send_hint(&ui_, items.len());
        });
    }
    {
        let weak = ui.as_weak();
        let selected = selected.clone();
        ui.on_tab_changed(move |tab| {
            let Some(ui_) = weak.upgrade() else { return };
            if tab == 1 {
                let n = selected.lock().unwrap().len();
                maybe_set_send_hint(&ui_, n);
            }
        });
    }
    // Drag & drop: accept external file/folder drags, add to the send
    // list and switch to the Send tab.
    ui.on_drop_accepted(|data| data.has_file_paths());
    {
        let weak = ui.as_weak();
        let selected = selected.clone();
        ui.on_files_dropped(move |data| {
            let Some(ui_) = weak.upgrade() else { return };
            let Ok(paths) = data.file_paths() else { return };
            let collected: Vec<PathBuf> = paths.map(|p| p.to_path_buf()).collect();
            add_dropped_paths(&ui_, &selected, collected);
        });
    }
    ui.on_send_to({
        let selected = selected.clone();
        let weak = ui.as_weak();
        let tx = std_cmd_tx.clone();
        move |device_id| {
            let Some(ui_) = weak.upgrade() else { return };
            let items: Vec<ShareItem> = {
                let mut guard = selected.lock().unwrap();
                std::mem::take(&mut *guard)
            };
            if items.is_empty() {
                return;
            }
            clip_log(&format!(
                "send_to device={device_id} kinds={:?}",
                items.iter().map(|i| i.kind()).collect::<Vec<_>>()
            ));
            refresh_selected_model(&ui_, &[]);
            ui_.set_transfer_active(true);
            ui_.set_transfer_tid("".into());
            ui_.set_transfer_detail("".into());
            let _ = tx.send(EngineCommand::Send {
                device_id: device_id.to_string(),
                items,
            });
        }
    });
    {
        let tx = std_cmd_tx.clone();
        ui.on_refresh_devices(move || {
            let _ = tx.send(EngineCommand::RefreshDevices);
        });
    }
    {
        let pending = pending_tid.clone();
        let weak = ui.as_weak();
        let tx = std_cmd_tx.clone();
        ui.on_respond_incoming(move |accept| {
            let Some(ui_) = weak.upgrade() else { return };
            ui_.set_show_incoming(false);
            clip_log(&format!("respond_incoming accept={accept}"));
            if let Some(tid) = pending.lock().unwrap().take() {
                let _ = tx.send(EngineCommand::Respond { tid, accept });
            }
        });
    }
    {
        let weak = ui.as_weak();
        let tx = std_cmd_tx.clone();
        ui.on_cancel_transfer(move || {
            let Some(ui_) = weak.upgrade() else { return };
            let tid = ui_.get_transfer_tid().to_string();
            let inbound = ui_.get_transfer_label().to_string().starts_with("接收");
            clip_log(&format!("cancel_transfer tid={tid} inbound={inbound}"));
            let _ = tx.send(EngineCommand::Cancel {
                tid: if tid.is_empty() { None } else { Some(tid) },
                inbound,
            });
        });
    }
    {
        let weak = ui.as_weak();
        let success_path_cb = success_path.clone();
        ui.on_open_success_path(move || {
            let path = success_path_cb.lock().unwrap().clone();
            if !path.as_os_str().is_empty() {
                // Folders/files: manager opens; clipboard/text saved file
                // also revealed for convenience.
                reveal_in_file_manager(&path);
            }
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_close_success(move || {
            let Some(ui_) = weak.upgrade() else { return };
            // Close this reception session: dismiss popup and reset
            // transfer progress/active state for the next transfer.
            ui_.set_show_success(false);
            ui_.set_transfer_active(false);
            ui_.set_progress(0.0);
            ui_.set_transfer_label("".into());
        });
    }
    {
        let weak = ui.as_weak();
        let local = local_device.clone();
        let invite = invite_text.clone();
        let settings_c = settings_state.clone();
        ui.on_open_qr(move || {
            let Some(ui_) = weak.upgrade() else { return };
            if let Some(d) = local.lock().unwrap().as_ref() {
                let st = settings_c.lock().unwrap().clone();
                let url = invite_for(d, &st.router_endpoint).to_url();
                *invite.lock().unwrap() = url.clone();
                ui_.set_invite_text(url.clone().into());
                if let Some(img) = qr_image_for(&url) {
                    ui_.set_qr_image(img);
                }
            }
            ui_.set_show_qr(true);
        });
    }
    {
        let weak = ui.as_weak();
        ui.on_close_qr(move || {
            if let Some(ui_) = weak.upgrade() {
                ui_.set_show_qr(false);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let invite = invite_text.clone();
        ui.on_copy_invite(move || {
            let Some(ui_) = weak.upgrade() else { return };
            let text = invite.lock().unwrap().clone();
            match write_clipboard_text(&text) {
                Ok(()) => {
                    ui_.set_status_text("邀请链接已复制".into());
                    show_toast("邀请链接已复制");
                }
                Err(e) => { ui_.set_status_text(format!("复制失败：{e}").into()); show_toast(&format!("复制失败：{e}")); },
            }
        });
    }
    {
        // Card copy icons: plain-text cards are not selectable, so each
        // card with an expand affordance carries a copy icon that lands
        // its key text on the system clipboard.
        fn report(ui_: &MainWindow, text: &str) {
            if text.trim().is_empty() {
                ui_.set_status_text("暂无可复制的内容".into());
                show_toast("暂无可复制的内容");
            } else {
                match write_clipboard_text(text) {
                    Ok(()) => {
                        ui_.set_status_text("已复制到剪贴板".into());
                        show_toast("已复制到剪贴板");
                    }
                    Err(e) => { ui_.set_status_text(format!("复制失败：{e}").into()); show_toast(&format!("复制失败：{e}")); },
                }
            }
        }
        let weak = ui.as_weak();
        ui.on_copy_text(move |text| {
            let Some(ui_) = weak.upgrade() else { return };
            report(&ui_, &text.to_string());
        });
        let weak = ui.as_weak();
        ui.on_copy_local_info(move || {
            use slint::Model as _;
            let Some(ui_) = weak.upgrade() else { return };
            let mut parts: Vec<String> = Vec::new();
            let name = ui_.get_device_name().to_string();
            if !name.is_empty() {
                parts.push(name);
            }
            let model = ui_.get_device_model().to_string();
            if !model.is_empty() {
                parts.push(model);
            }
            let lines = ui_.get_network_info_lines();
            for i in 0..lines.row_count() {
                if let Some(s) = lines.row_data(i) {
                    parts.push(s.to_string());
                }
            }
            let fp = ui_.get_fingerprint().to_string();
            if !fp.is_empty() {
                parts.push(format!("设备指纹（SHA-256）：{fp}"));
            }
            report(&ui_, &parts.join("\n"));
        });
        let weak = ui.as_weak();
        let devices = devices_state.clone();
        ui.on_copy_peer(move |id| {
            let Some(ui_) = weak.upgrade() else { return };
            let id = id.to_string();
            let text = {
                let list = devices.lock().unwrap();
                match list.iter().find(|d| d.id == id) {
                    Some(d) => {
                        let mut p = vec![format!("{}\n{}", d.name, d.model)];
                        if !d.ips.is_empty() {
                            p.push(format!("IP地址：{}", d.ips.join(", ")));
                        }
                        if !d.endpoints.is_empty() {
                            p.push(format!("端点：\n{}", d.endpoints.join("\n")));
                        }
                        p.push(format!("设备指纹（SHA-256）：{}", d.fingerprint));
                        p.join("\n")
                    }
                    None => String::new(),
                }
            };
            if text.is_empty() {
                ui_.set_status_text("未找到该设备".into());
                show_toast("未找到该设备");
            } else {
                report(&ui_, &text);
            }
        });
        let weak = ui.as_weak();
        ui.on_copy_history(move || {
            use slint::Model as _;
            let Some(ui_) = weak.upgrade() else { return };
            let items = ui_.get_history();
            let mut rows: Vec<String> = Vec::new();
            for i in 0..items.row_count() {
                if let Some(r) = items.row_data(i) {
                    rows.push(format!("{} {} {} {}", r.direction, r.peer, r.detail, r.meta));
                }
            }
            report(&ui_, &rows.join("\n"));
        });
    }
    {
        let weak = ui.as_weak();
        let tx = std_cmd_tx.clone();
        ui.on_chat_send(move || {
            let Some(ui_) = weak.upgrade() else { return };
            let text = ui_.get_chat_input().to_string();
            if text.trim().is_empty() {
                return;
            }
            let target = ui_.get_chat_target().to_string();
            let (to, group) = if target == "__group__" {
                (None, Some("all".to_string()))
            } else {
                (Some(target), None)
            };
            let _ = tx.send(EngineCommand::SendChat { to, group, text });
            ui_.set_chat_input("".into());
        });
    }
    {
        let weak = ui.as_weak();
        let chat_state_c = chat_state.clone();
        let own_id_c = settings.device_id.clone();
        ui.on_chat_select(move |id| {
            let Some(ui_) = weak.upgrade() else { return };
            ui_.set_chat_target(id.clone());
            let id = id.to_string();
            refresh_chat_messages(&ui_, &chat_state_c.lock().unwrap(), &own_id_c, &id);
        });
    }
    {
        let weak = ui.as_weak();
        let selected = selected.clone();
        let timer = picker_timer.clone();
        ui.on_pick_download_dir(move || {
            let Some(ui_) = weak.upgrade() else { return };
            start_picker(&timer, &ui_, &selected, "dir");
        });
    }
    {
        let weak = ui.as_weak();
        let settings_c = settings_state.clone();
        let tx = std_cmd_tx.clone();
        ui.on_save_settings(move || {
            let Some(ui_) = weak.upgrade() else { return };
            let mut st = settings_c.lock().unwrap().clone();
            st.device_name = ui_.get_device_name().to_string();
            // Saving in Settings locks the name: stop rotating the alias.
            st.name_auto = false;
            st.download_dir = ui_.get_download_dir().to_string();
            st.router_endpoint = ui_.get_router_endpoint().to_string();
            // Pasted invite link -> auto-fill router.
            let invite_in = ui_.get_invite_input().to_string();
            if let Some(inv) = ShareInvite::parse(&invite_in) {
                if let Some(r) = inv.router {
                    st.router_endpoint = r;
                    ui_.set_router_endpoint(st.router_endpoint.clone().into());
                }
            }
            // Derived, not a toggle: non-empty endpoint = hybrid uplink.
            st.via_router = !st.router_endpoint.trim().is_empty();
            save_settings(&st);
            *settings_c.lock().unwrap() = st.clone();
            let router_field = if !st.router_endpoint.trim().is_empty() {
                Some(st.router_endpoint.clone())
            } else {
                None
            };
            let _ = tx.send(EngineCommand::Restart {
                router_endpoint: router_field,
            });
            ui_.set_status_text("设置已保存并正在重连…（设备名/下载目录在重启应用后生效）".into());
            show_toast("设置已保存并正在重连");
        });
    }

    #[cfg(target_os = "macos")]
    mac_drag::spawn_install(ui.as_weak(), selected.clone());

    ui.run().expect("run UI");
    let _ = std_cmd_tx.send(EngineCommand::Shutdown);
    drop(runtime);
}

/// Native macOS Finder drag-and-drop.
///
/// Slint 1.19's winit backend does not forward OS file drag events
/// (`HoveredFile`/`DroppedFile`) to `DropArea`, so external Finder drags
/// never arrive. As a workaround we dynamically subclass the winit
/// content view at runtime, register it for file URLs, and forward
/// dropped file paths into the same add-to-send-list path. Every step is
/// best-effort: any failure leaves the app untouched.
#[cfg(target_os = "macos")]
mod mac_drag {
    use super::{add_dropped_paths, MainWindow};
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, Sel};
    use objc2::{msg_send, sel};
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{NSArray, NSString};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::sync::Arc;

    static TX: std::sync::OnceLock<mpsc::Sender<Vec<PathBuf>>> = std::sync::OnceLock::new();
    static INSTALLED: AtomicBool = AtomicBool::new(false);

    fn percent_decode(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && i + 2 < bytes.len() {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex, 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    unsafe extern "C" fn dragging_entered(
        _this: &NSObject,
        _sel: Sel,
        _sender: &NSObject,
    ) -> usize {
        1 // NSDragOperationCopy
    }

    unsafe extern "C" fn prepare_for_drag(_this: &NSObject, _sel: Sel, _sender: &NSObject) -> Bool {
        Bool::new(true)
    }

    unsafe extern "C" fn dragging_exited(_this: &NSObject, _sel: Sel, _sender: &NSObject) {}

    fn perform_drag_inner(sender: &NSObject) -> Bool {
        let Some(tx) = TX.get() else {
            return Bool::new(false);
        };
        let pb: *mut AnyObject = unsafe { msg_send![sender, draggingPasteboard] };
        if pb.is_null() {
            return Bool::new(false);
        }
        // NOTE: objects returned by msg_send! here are autoreleased (+0);
        // we borrow raw pointers only and copy out Rust strings while the
        // drag handler's autorelease pool is alive. Taking ownership via
        // Retained::from_raw would double-release and crash in pool pop.
        fn cstr_of(obj: *mut AnyObject) -> Option<String> {
            if obj.is_null() {
                return None;
            }
            let c: *const std::ffi::c_char = unsafe { msg_send![&*obj, UTF8String] };
            if c.is_null() {
                return None;
            }
            Some(
                unsafe { std::ffi::CStr::from_ptr(c) }
                    .to_string_lossy()
                    .into_owned(),
            )
        }
        fn list_objects(pb: *mut AnyObject, ty: &NSString) -> Vec<*mut AnyObject> {
            let list: *mut AnyObject = unsafe { msg_send![&*pb, propertyListForType: &*ty] };
            if list.is_null() {
                return Vec::new();
            }
            let count: usize = unsafe { msg_send![&*list, count] };
            let mut out = Vec::new();
            for i in 0..count {
                let obj: *mut AnyObject = unsafe { msg_send![&*list, objectAtIndex: i] };
                if !obj.is_null() {
                    out.push(obj);
                }
            }
            out
        }
        let mut paths: Vec<PathBuf> = Vec::new();
        // Preferred: NSFilenamesPboardType gives NSString paths directly.
        let ty_names = NSString::from_str("NSFilenamesPboardType");
        for obj in list_objects(pb, &ty_names) {
            if let Some(s) = cstr_of(obj) {
                if !s.is_empty() {
                    paths.push(PathBuf::from(s));
                }
            }
        }
        // Fallback: public.file-url gives NSURL objects; read `-path`
        // (guarded by respondsToSelector so NSString objects are safe).
        if paths.is_empty() {
            let ty_url = NSString::from_str("public.file-url");
            for obj in list_objects(pb, &ty_url) {
                let has_path: Bool = unsafe { msg_send![&*obj, respondsToSelector: sel!(path)] };
                if has_path.as_bool() {
                    let p: *mut AnyObject = unsafe { msg_send![&*obj, path] };
                    if let Some(s) = cstr_of(p) {
                        let decoded = percent_decode(&s);
                        if !decoded.is_empty() {
                            paths.push(PathBuf::from(decoded));
                        }
                    }
                } else if let Some(s) = cstr_of(obj) {
                    if let Some(rest) = s.strip_prefix("file://") {
                        let decoded = percent_decode(rest);
                        if !decoded.is_empty() {
                            paths.push(PathBuf::from(decoded));
                        }
                    }
                }
            }
        }
        if paths.is_empty() {
            return Bool::new(false);
        }
        Bool::new(tx.send(paths).is_ok())
    }

    unsafe extern "C" fn perform_drag(_this: &NSObject, _sel: Sel, sender: &NSObject) -> Bool {
        // Never panic across the FFI boundary (would abort the process).
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| perform_drag_inner(sender)))
            .unwrap_or_else(|_| Bool::new(false))
    }

    fn subclass_of(superclass: &AnyClass) -> Option<&'static AnyClass> {
        static SUB: std::sync::OnceLock<Option<&'static AnyClass>> = std::sync::OnceLock::new();
        SUB.get_or_init(|| unsafe {
            let cls = objc2::ffi::objc_allocateClassPair(
                superclass as *const AnyClass,
                c"MaoshanDragView".as_ptr(),
                0,
            );
            if cls.is_null() {
                return None;
            }
            let add = |sel: Sel, imp: *const (), types: &std::ffi::CStr| {
                let imp: objc2::runtime::Imp = std::mem::transmute(imp);
                objc2::ffi::class_addMethod(cls, sel, imp, types.as_ptr());
            };
            add(
                sel!(draggingEntered:),
                dragging_entered as *const (),
                c"Q@:@",
            );
            add(
                sel!(prepareForDragOperation:),
                prepare_for_drag as *const (),
                c"B@:@",
            );
            add(sel!(draggingExited:), dragging_exited as *const (), c"v@:@");
            add(
                sel!(performDragOperation:),
                perform_drag as *const (),
                c"B@:@",
            );
            objc2::ffi::objc_registerClassPair(cls);
            Some(&*cls)
        })
        .as_ref()
        .copied()
    }

    fn install() {
        if INSTALLED.swap(true, Ordering::SeqCst) {
            return;
        }
        unsafe {
            let Some(mtm) = objc2::MainThreadMarker::new() else {
                return;
            };
            let app = NSApplication::sharedApplication(mtm);
            let windows = app.windows();
            for win in windows.iter() {
                let title = win.title().to_string();
                if !(title.contains("茅山") || title.contains("Maoshan")) {
                    continue;
                }
                let Some(view) = win.contentView() else {
                    continue;
                };
                let superclass: &AnyClass = view.class();
                let Some(sub) = subclass_of(superclass) else {
                    return;
                };
                objc2::ffi::object_setClass(
                    Retained::as_ptr(&view).cast::<AnyObject>().cast_mut(),
                    std::ptr::from_ref(sub).cast_mut(),
                );
                let types: Retained<NSArray<NSString>> = NSArray::from_slice(&[
                    &*NSString::from_str("public.file-url"),
                    &*NSString::from_str("NSFilenamesPboardType"),
                ]);
                let _: () = msg_send![&*view, registerForDraggedTypes: &*types];
                return;
            }
        }
    }

    pub fn spawn_install(
        weak: slint::Weak<MainWindow>,
        selected: Arc<std::sync::Mutex<Vec<super::ShareItem>>>,
    ) {
        let (tx, rx) = mpsc::channel::<Vec<PathBuf>>();
        let _ = TX.set(tx);
        // Forwarder: native drop paths -> UI thread add-to-send-list.
        std::thread::spawn(move || {
            while let Ok(paths) = rx.recv() {
                let weak = weak.clone();
                let selected = selected.clone();
                if slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        add_dropped_paths(&ui, &selected, paths);
                    }
                })
                .is_err()
                {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1500));
            let _ = slint::invoke_from_event_loop(install);
        });
    }
}
