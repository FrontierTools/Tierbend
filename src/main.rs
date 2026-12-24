#![cfg_attr(
    all(windows, not(debug_assertions), feature = "desktop"),
    windows_subsystem = "windows"
)]

use std::fs::{File, OpenOptions};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use tierbend::config;
use tierbend::server::{self, AppState, SharedState};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "tierbend", version, about = "Tierbend · 多厂商多账号 API 聚合池")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 启动桌面窗口（托盘常驻）
    Desktop {
        /// 可选：指定配置文件；省略时依次查找当前目录/程序目录的 config.yaml，
        /// 再回落到 %APPDATA%\Tierbend\config.yaml（首次运行自动生成）
        #[arg(short, long)]
        config: Option<String>,
    },
    /// 无窗口后台服务
    Serve {
        #[arg(short, long, default_value = "config.yaml")]
        config: String,
    },
    /// 校验并打印配置摘要
    Check {
        #[arg(short, long, default_value = "config.yaml")]
        config: String,
    },
    /// 以 JSON 打印路由表
    Routes {
        #[arg(short, long, default_value = "config.yaml")]
        config: String,
    },
}

fn load(path: &str) -> config::Config {
    match config::load(path) {
        Ok(cfg) => {
            let _ = tierbend::i18n::apply_config(&cfg.server.language);
            cfg
        }
        Err(e) => {
            eprintln!("配置错误: {e}");
            std::process::exit(2);
        }
    }
}

fn shared_from(cfg: config::Config) -> anyhow::Result<SharedState> {
    Ok(Arc::new(RwLock::new(AppState::new(Arc::new(cfg))?)))
}

/// 持有到进程退出：同一配置文件目录只允许一个 Tierbend 实例。
struct InstanceLock {
    _file: File,
}

fn acquire_instance_lock(cfg: &config::Config) -> anyhow::Result<InstanceLock> {
    let dir = cfg
        .path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let lock_dir = dir.join(".tierbend");
    std::fs::create_dir_all(&lock_dir)?;
    let path = lock_dir.join("tierbend.lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&path)?;
    match file.try_lock() {
        Ok(()) => Ok(InstanceLock { _file: file }),
        Err(std::fs::TryLockError::WouldBlock) => Err(anyhow::anyhow!(
            "已有 Tierbend 实例在使用同一配置运行（{}）；请先从托盘退出旧实例再启动",
            path.display()
        )),
        Err(std::fs::TryLockError::Error(e)) => Err(anyhow::anyhow!("获取运行锁失败: {e}")),
    }
}

/// 启动时按 `server.log_retention_days` 清理过期请求日志（0 表示永久保留）。
fn prune_old_logs(cfg: &config::Config) {
    if cfg.server.log_retention_days <= 0 {
        return;
    }
    match tierbend::store::Store::open(config::resolve_db_path(cfg)) {
        Ok(store) => {
            let deleted = store.prune_requests(cfg.server.log_retention_days);
            if deleted > 0 {
                println!(
                    "已清理 {} 条超过 {} 天的请求日志",
                    deleted, cfg.server.log_retention_days
                );
            }
        }
        Err(e) => eprintln!("启动清理旧日志失败（忽略）: {e}"),
    }
}

const DEFAULT_CONFIG: &str = include_str!("../assets/config/default.yaml");

fn app_config_dir() -> PathBuf {
    if let Some(v) = std::env::var_os("APPDATA") {
        if !v.is_empty() {
            return PathBuf::from(v).join("Tierbend");
        }
    }
    if let Some(v) = std::env::var_os("XDG_CONFIG_HOME") {
        if !v.is_empty() {
            return PathBuf::from(v).join("tierbend");
        }
    }
    if let Some(v) = std::env::var_os("HOME") {
        if !v.is_empty() {
            return PathBuf::from(v).join(".config").join("tierbend");
        }
    }
    PathBuf::from(".")
}

/// 桌面版启动配置解析：显式 -c > 当前目录/程序目录及祖先的 config.yaml >
/// %APPDATA%\Tierbend\config.yaml（不存在则写入内嵌默认配置）。
fn resolve_desktop_config(explicit: Option<&str>) -> anyhow::Result<PathBuf> {
    if let Some(p) = explicit {
        return Ok(PathBuf::from(p));
    }
    if let Some(existing) = find_existing_config() {
        return Ok(existing);
    }
    let dir = app_config_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| anyhow::anyhow!("创建配置目录 {} 失败: {e}", dir.display()))?;
    let path = dir.join("config.yaml");
    if !path.is_file() {
        std::fs::write(&path, DEFAULT_CONFIG)
            .map_err(|e| anyhow::anyhow!("写入默认配置 {} 失败: {e}", path.display()))?;
    }
    Ok(path)
}

#[cfg(all(windows, feature = "desktop"))]
fn show_native_dialog(title: &str, msg: &str, error: bool) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(
            hwnd: *mut std::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }
    let text: Vec<u16> = msg.encode_utf16().chain(std::iter::once(0)).collect();
    let cap: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            cap.as_ptr(),
            if error { 0x10 } else { 0x40 },
        );
    }
}

#[cfg(not(all(windows, feature = "desktop")))]
fn show_native_dialog(_title: &str, _msg: &str, _error: bool) {}

fn dialog_enabled() -> bool {
    std::env::var_os("TIERBEND_NO_DIALOG").is_none()
}

async fn run_headless(config_path: &str) -> anyhow::Result<()> {
    let cfg = load(config_path);
    let _lock = acquire_instance_lock(&cfg)?;
    prune_old_logs(&cfg);
    let host = cfg.server.host.clone();
    let port = cfg.server.port;
    let state = shared_from(cfg)?;
    let app = server::router(state.clone());
    let addr = format!("{host}:{port}");
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|e| anyhow::anyhow!("监听 {addr} 失败（端口可能被占用）: {e}"))?;
    println!("Tierbend {} 监听 http://{addr}", env!("CARGO_PKG_VERSION"));
    println!("  唯一 API 入口  http://{addr}/v1");
    println!("  Web 控制台     http://{addr}/");
    axum::serve(listener, app).await?;
    Ok(())
}

#[cfg(feature = "desktop")]
fn run_desktop(config_path: &str) -> anyhow::Result<()> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    use tauri::Manager;

    let cfg = config::load(config_path).map_err(|e| anyhow::anyhow!("配置错误: {e}"))?;
    let init_script = format!(
        "try {{ window.localStorage.setItem('tierbend-token', {}); }} catch (e) {{}}",
        serde_json::to_string(&cfg.server.dashboard_token).unwrap_or_else(|_| "\"\"".to_string())
    );
    let _lock = acquire_instance_lock(&cfg)?;
    prune_old_logs(&cfg);
    let host = cfg.server.host.clone();
    let port = cfg.server.port;
    let bind_host = if host.is_empty() {
        "127.0.0.1".to_string()
    } else {
        host.clone()
    };
    let addr = format!("{bind_host}:{port}");
    // 同步绑定端口：端口被占用/无权限时直接返回错误，不再打开空白窗口。
    let std_listener = std::net::TcpListener::bind(&addr)
        .map_err(|e| anyhow::anyhow!("监听 {addr} 失败（端口可能被占用）: {e}"))?;
    std_listener.set_nonblocking(true)?;
    let shared = shared_from(cfg)?;
    let shared_srv = shared.clone();
    let bind_addr = addr.clone();
    std::thread::spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                eprintln!("运行时启动失败: {e}");
                return;
            }
        };
        rt.block_on(async move {
            let listener = match tokio::net::TcpListener::from_std(std_listener) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("监听 {bind_addr} 初始化失败: {e}");
                    return;
                }
            };
            let app = server::router(shared_srv);
            if let Err(e) = axum::serve(listener, app).await {
                eprintln!("服务退出: {e}");
            }
        });
    });

    let client_host = if bind_host == "0.0.0.0" {
        "127.0.0.1".to_string()
    } else {
        bind_host.clone()
    };
    for _ in 0..100 {
        if std::net::TcpStream::connect((client_host.as_str(), port)).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let url: tauri::Url = format!("http://{client_host}:{port}/")
        .parse()
        .map_err(|e| anyhow::anyhow!("URL 无效: {e}"))?;

    fn show_main(app: &tauri::AppHandle) {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
    }

    fn build_menu(
        app: &tauri::AppHandle,
        shared: &SharedState,
    ) -> Result<Menu<tauri::Wry>, Box<dyn std::error::Error>> {
        let state = shared.read().unwrap().clone();
        let quotas = state.pool.quota_snapshots();
        let accounts = state.pool.snapshot();
        let policy = &state.cfg.pool.quota;
        // 与总览/调度同源：复用 runtime::live_remaining（最差窗口剩余 + 同一组阈值）
        let live_stats = |name: &str| -> Option<(f64, bool, String)> {
            let windows = state.pool.live_quota(name)?;
            let q = state
                .cfg
                .find_account(name)
                .and_then(|(_, a)| a.quota.as_ref());
            let (remaining, zone) = tierbend::runtime::live_remaining(&windows, policy, q)?;
            Some((remaining, true, zone))
        };
        let mut pool_remaining_sum = 0.0f64;
        let mut pool_count = 0usize;
        let mut any_live = false;
        for a in &accounts {
            if a.get("state").and_then(|v| v.as_str()) == Some("disabled") {
                continue;
            }
            let Some(name) = a.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            if let Some((remaining, _, _)) = live_stats(name) {
                any_live = true;
                pool_remaining_sum += remaining;
                pool_count += 1;
            } else if let Some(q) = quotas.get(name) {
                pool_remaining_sum += q.remaining_ratio;
                pool_count += 1;
            }
        }
        let avg_remaining = if pool_count > 0 {
            (pool_remaining_sum / pool_count as f64).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let stats = state.store.stats_since(tierbend::store::now_ts() - 86_400);
        let reqs = stats.get("requests").and_then(|v| v.as_i64()).unwrap_or(0);
        let units = stats.get("weighted_units").and_then(|v| v.as_f64()).unwrap_or(0.0);

        let lang = tierbend::i18n::resolve_language(&state.cfg.server.language);
        let tr = |s: &str| tierbend::i18n::translate(lang, s);
        let menu = Menu::new(app)?;
        let open = MenuItem::with_id(app, "open", tr("打开 Tierbend"), true, None::<&str>)?;
        menu.append(&open)?;
        menu.append(&PredefinedMenuItem::separator(app)?)?;

        let pool_line = if pool_count > 0 {
            let suffix = if any_live { tr(" · 实时口径") } else { String::new() };
            tierbend::i18n::fmt(
                lang,
                "统一池剩余约 {0}% · {1} 个账号{2}",
                &[
                    format!("{:.1}", avg_remaining * 100.0),
                    pool_count.to_string(),
                    suffix,
                ],
            )
        } else {
            tr("当前仅免费/未计量通道")
        };
        let info_pool = MenuItem::with_id(app, "info-pool", pool_line, false, None::<&str>)?;
        menu.append(&info_pool)?;
        let info_24h = MenuItem::with_id(
            app,
            "info-24h",
            tierbend::i18n::fmt(
                lang,
                "近 24h · {0} 请求 · {1} 额度点",
                &[reqs.to_string(), format!("{units:.1}")],
            ),
            false,
            None::<&str>,
        )?;
        menu.append(&info_24h)?;
        menu.append(&PredefinedMenuItem::separator(app)?)?;

        let mut idx = 0usize;
        for a in &accounts {
            let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("-");
            let label = if a.get("state").and_then(|v| v.as_str()) == Some("disabled") {
                tierbend::i18n::fmt(lang, "{0} · 已停用", &[name.to_string()])
            } else if let Some((remaining, _, zone)) = live_stats(name) {
                let zone_txt = match zone.as_str() {
                    "hard" => tr("硬保留线"),
                    _ => tr("正常区"),
                };
                tierbend::i18n::fmt(
                    lang,
                    "{0} · 剩余 {1}% · {2} · 实时",
                    &[
                        name.to_string(),
                        format!("{:.0}", (remaining * 100.0).clamp(0.0, 100.0)),
                        zone_txt,
                    ],
                )
            } else if let Some(q) = quotas.get(name) {
                let zone = match q.zone.as_str() {
                    "hard" => tr("硬保留线"),
                    _ => tr("正常区"),
                };
                tierbend::i18n::fmt(
                    lang,
                    "{0} · 剩余 {1}% · {2}",
                    &[
                        name.to_string(),
                        format!("{:.0}", (q.remaining_ratio * 100.0).clamp(0.0, 100.0)),
                        zone,
                    ],
                )
            } else if a.get("state").and_then(|v| v.as_str()) == Some("cooldown") {
                tierbend::i18n::fmt(lang, "{0} · 冷却中", &[name.to_string()])
            } else {
                tierbend::i18n::fmt(lang, "{0} · 免费通道", &[name.to_string()])
            };
            let item = MenuItem::with_id(app, format!("acc-{idx}"), label, false, None::<&str>)?;
            idx += 1;
            menu.append(&item)?;
        }
        menu.append(&PredefinedMenuItem::separator(app)?)?;
        let quit = MenuItem::with_id(app, "quit", tr("退出 Tierbend"), true, None::<&str>)?;
        menu.append(&quit)?;
        Ok(menu)
    }

    let shared_setup = shared.clone();
    let app = tauri::Builder::default()
        .setup(move |app| {
            let handle = app.handle().clone();
            let menu = build_menu(&handle, &shared_setup)?;
            let icon = tauri::image::Image::from_bytes(include_bytes!("../assets/icons/32x32.png"))?;
            let _tray = TrayIconBuilder::with_id("tierbend-tray")
                .icon(icon)
                .tooltip("Tierbend")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => show_main(app),
                    "quit" => app.exit(0),
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main(tray.app_handle());
                    }
                })
                .build(&handle)?;

            tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::External(url))
                .title("Tierbend")
                .inner_size(1180.0, 820.0)
                .min_inner_size(900.0, 620.0)
                .center()
                .icon(tauri::image::Image::from_bytes(include_bytes!("../assets/icons/icon.png"))?)?
                .initialization_script(&init_script)
                .build()?;

            // 定时刷新托盘菜单里的用量/进度
            let shared_tick = shared_setup.clone();
            let handle_tick = handle.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(15)).await;
                    let h = handle_tick.clone();
                    let s = shared_tick.clone();
                    let _ = handle_tick.run_on_main_thread(move || {
                        if let Some(tray) = h.tray_by_id("tierbend-tray") {
                            if let Ok(m) = build_menu(&h, &s) {
                                let _ = tray.set_menu(Some(m));
                            }
                        }
                    });
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
                if let Some(tray) = window.app_handle().tray_by_id("tierbend-tray") {
                    let lang = tierbend::i18n::active();
                    let tip = tierbend::i18n::translate(lang, "Tierbend · 已收起到托盘（右键可退出）");
                    let _ = tray.set_tooltip(Some(tip));
                }
            }
        })
        .build(tauri::generate_context!())
        .map_err(|e| anyhow::anyhow!("桌面初始化失败: {e}"))?;

    app.run(|_app, event| {
        if let tauri::RunEvent::ExitRequested { code, api, .. } = event {
            // 只有托盘“退出”显式 exit 才真正退出；关窗只是隐藏
            if code.is_none() {
                api.prevent_exit();
            }
        }
    });
    Ok(())
}

#[cfg(not(feature = "desktop"))]
fn run_desktop(_config_path: &str) -> anyhow::Result<()> {
    anyhow::bail!("当前构建未启用 desktop 特性，请用 --features desktop 重新构建")
}

fn print_routes(cfg: &config::Config) -> anyhow::Result<()> {
    let mut out = serde_json::Map::new();
    for (alias, route) in &cfg.routes {
        out.insert(
            alias.clone(),
            serde_json::json!(route
                .targets
                .iter()
                .map(|t| serde_json::json!({
                    "provider": t.provider,
                    "upstream_model": t.upstream_model,
                    "priority": t.priority,
                    "weight": t.weight,
                }))
                .collect::<Vec<_>>()),
        );
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::Value::Object(out))?
    );
    Ok(())
}

fn check_config(path: &str) {
    let cfg = load(path);
    println!("Tierbend {} 配置 {}", env!("CARGO_PKG_VERSION"), cfg.path.display());
    println!("监听     http://{}:{}", cfg.server.host, cfg.server.port);
    println!("API 入口 http://{}:{}/v1", cfg.server.host, cfg.server.port);
    println!("默认模型 {}", cfg.default_route_model().unwrap_or("(无)"));
    println!(
        "调度     {} · 尝试 {} · free_first={} sync={:?} hard_floor={}",
        cfg.pool.strategy,
        cfg.pool.max_attempts,
        cfg.pool.quota.free_first,
        cfg.pool.quota.sync,
        cfg.pool.quota.hard_floor
    );
    println!(
        "代理     模式 {:?} · 候选 {}",
        cfg.network.proxy.mode,
        tierbend::network::candidates(&cfg.network.proxy).join(", ")
    );
    if cfg.server.client_key_auto || cfg.server.dashboard_token_auto {
        let dir = cfg
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        println!(
            "自动密钥 占位/空密钥已替换为随机值（重启复用；{}）",
            dir.join(".tierbend").join("secrets.json").display()
        );
    }
    let mut total_accounts = 0usize;
    for p in cfg.providers.values() {
        println!(
            "[{}] wire={} auth={:?} {}",
            p.name,
            p.wire.as_str(),
            p.auth,
            p.url()
        );
        for a in &p.accounts {
            total_accounts += 1;
            let quota = a
                .quota
                .as_ref()
                .map(|q| format!("额度 {:.0}/{:.0}h", q.limit, q.period_seconds as f64 / 3600.0))
                .unwrap_or_else(|| "免费/未计量".into());
            println!(
                "  - {:<12} 并发 {:<2} key {:<16} 来源 {:<18} {}",
                a.name, a.max_concurrency, a.display_key, a.key_source, quota
            );
        }
    }
    for (alias, route) in &cfg.routes {
        let chain = route
            .targets
            .iter()
            .map(|t| format!("{}({},P{})", t.provider, t.upstream_model, t.priority))
            .collect::<Vec<_>>()
            .join(" -> ");
        println!("模型 {alias:<28} {chain}");
    }
    println!(
        "\n共 {} 个供应商 / {} 个账号 / {} 个模型",
        cfg.providers.len(),
        total_accounts,
        cfg.routes.len()
    );
}

fn find_existing_config() -> Option<PathBuf> {
    let mut starts: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        starts.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            starts.push(dir.to_path_buf());
        }
    }
    for start in starts {
        for dir in start.ancestors().take(6) {
            let candidate = dir.join("config.yaml");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// 桌面启动入口：负责首次配置生成与失败弹窗（GUI 子系统无控制台时也能看到原因）。
fn launch_desktop(explicit: Option<&str>) -> anyhow::Result<()> {
    let path = match resolve_desktop_config(explicit) {
        Ok(p) => p,
        Err(e) => {
            let lang = tierbend::i18n::resolve_language("auto");
            let msg = tierbend::i18n::fmt(lang, "Tierbend 初始化配置失败： {0}", &[e.to_string()]);
            if dialog_enabled() {
                show_native_dialog("Tierbend", &msg, true);
            }
            return Err(e);
        }
    };
    let lang = config::load(&path)
        .map(|c| tierbend::i18n::resolve_language(&c.server.language))
        .unwrap_or_else(|_| tierbend::i18n::resolve_language("auto"));
    match run_desktop(&path.to_string_lossy()) {
        Ok(()) => Ok(()),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("已有 Tierbend 实例") {
                if dialog_enabled() {
                    show_native_dialog(
                        "Tierbend",
                        &tierbend::i18n::translate(
                            lang,
                            "Tierbend 已在运行，请查看系统托盘图标（右键可打开或退出）。",
                        ),
                        false,
                    );
                }
                return Ok(());
            }
            if dialog_enabled() {
                show_native_dialog(
                    "Tierbend",
                    &tierbend::i18n::fmt(lang, "Tierbend 启动失败： {0}", &[msg]),
                    true,
                );
            }
            Err(e)
        }
    }
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Desktop { config }) => launch_desktop(config.as_deref()),
        Some(Command::Serve { config }) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            rt.block_on(run_headless(&config))
        }
        Some(Command::Check { config }) => {
            check_config(&config);
            Ok(())
        }
        Some(Command::Routes { config }) => {
            let cfg = load(&config);
            print_routes(&cfg)
        }
        None => launch_desktop(None),
    }
}
