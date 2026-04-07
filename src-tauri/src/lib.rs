use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    collections::HashSet,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{
    menu::MenuEvent,
    menu::{Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, WindowEvent,
};

const CONFIG_FILE_NAME: &str = "services.json";
const TRAY_ID: &str = "main-tray";
const TRAY_SHOW_ID: &str = "show";
const TRAY_QUIT_ID: &str = "quit";
const MENU_ZOOM_IN_ID: &str = "zoom-in";
const MENU_ZOOM_OUT_ID: &str = "zoom-out";
const MENU_ZOOM_RESET_ID: &str = "zoom-reset";
const MACOS_LAUNCH_AGENT_ID: &str = "com.kiwi.pipi-service-manager";
const DEFAULT_ZOOM_FACTOR: f64 = 1.0;
const MIN_ZOOM_FACTOR: f64 = 0.4;
const MAX_ZOOM_FACTOR: f64 = 3.0;
const ZOOM_STEP: f64 = 0.2;
const DEFAULT_SERVICES_TOML: &str = include_str!("../default_services.toml");

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ServiceConfig {
    id: String,
    name: String,
    start_command: String,
    stop_command: String,
    check_command: String,
    auto_start: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyEnvVar {
    key: String,
    value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyServiceConfig {
    id: String,
    name: String,
    working_dir: String,
    program: String,
    args: Vec<String>,
    env: Vec<LegacyEnvVar>,
    pid_file: String,
    log_file: String,
    auto_start: bool,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct AppConfig {
    launch_at_login: bool,
    services: Vec<ServiceConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyAppConfig {
    launch_at_login: bool,
    services: Vec<LegacyServiceConfig>,
}

impl Default for AppConfig {
    fn default() -> Self {
        load_default_config_from_toml().unwrap_or_else(|error| {
            panic!("failed to parse default_services.toml: {error}")
        })
    }
}

impl From<LegacyServiceConfig> for ServiceConfig {
    fn from(value: LegacyServiceConfig) -> Self {
        let mut start_script = String::new();
        start_script.push_str(&format!("cd {}\n\n", shell_single_quote(&value.working_dir)));

        if !value.env.is_empty() {
            for env in &value.env {
                start_script.push_str(&format!(
                    "{}={} \\\n",
                    env.key.trim(),
                    shell_single_quote(&env.value)
                ));
            }
        }

        let command = std::iter::once(value.program.clone())
            .chain(value.args.iter().cloned())
            .map(|part| shell_single_quote(&part))
            .collect::<Vec<_>>()
            .join(" ");

        start_script.push_str(&format!(
            "nohup {} \\\n> {} 2>&1 &\n\necho $! > {}",
            command,
            shell_single_quote(&value.log_file),
            shell_single_quote(&value.pid_file)
        ));

        let stop_command = format!(
            "kill \"$(cat {})\" && rm -f {}",
            shell_single_quote(&value.pid_file),
            shell_single_quote(&value.pid_file)
        );

        let check_command = format!(
            "if [ -f {pid} ] && kill -0 \"$(cat {pid})\" 2>/dev/null; then echo 1; else echo 0; fi",
            pid = shell_single_quote(&value.pid_file)
        );

        Self {
            id: value.id,
            name: value.name,
            start_command: start_script,
            stop_command,
            check_command,
            auto_start: value.auto_start,
        }
    }
}

impl From<LegacyAppConfig> for AppConfig {
    fn from(value: LegacyAppConfig) -> Self {
        Self {
            launch_at_login: value.launch_at_login,
            services: value.services.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ServiceStatus {
    service_id: String,
    state: String,
    summary: String,
    command_output: String,
    checked_at: u64,
}

#[derive(Debug, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct AppSnapshot {
    config: AppConfig,
    statuses: Vec<ServiceStatus>,
    launch_at_login_supported: bool,
}

struct AppState {
    config: Mutex<AppConfig>,
    zoom_factor: Mutex<f64>,
    quitting: AtomicBool,
}

impl AppState {
    fn new(config: AppConfig) -> Self {
        Self {
            config: Mutex::new(config),
            zoom_factor: Mutex::new(DEFAULT_ZOOM_FACTOR),
            quitting: AtomicBool::new(false),
        }
    }
}

#[tauri::command]
fn get_snapshot(app: AppHandle) -> Result<AppSnapshot, String> {
    let config = current_config(&app)?;
    Ok(AppSnapshot {
        statuses: collect_statuses(&config),
        config,
        launch_at_login_supported: launch_at_login_supported(),
    })
}

#[tauri::command]
fn save_config(app: AppHandle, config: AppConfig) -> Result<AppSnapshot, String> {
    let mut config = config;
    normalize_service_ids(&mut config);
    validate_config(&config)?;
    write_config(&app, &config)?;
    apply_launch_at_login(config.launch_at_login)?;

    let state = app.state::<AppState>();
    {
        let mut stored = state.config.lock().map_err(|err| err.to_string())?;
        *stored = config.clone();
    }

    Ok(AppSnapshot {
        statuses: collect_statuses(&config),
        config,
        launch_at_login_supported: launch_at_login_supported(),
    })
}

#[tauri::command]
fn refresh_statuses(app: AppHandle) -> Result<Vec<ServiceStatus>, String> {
    let config = current_config(&app)?;
    Ok(collect_statuses(&config))
}

#[tauri::command]
fn start_service(app: AppHandle, service_id: String) -> Result<ServiceStatus, String> {
    let service = find_service(&app, &service_id)?;
    run_shell(&service.start_command)?;
    Ok(check_service(&service))
}

#[tauri::command]
fn stop_service(app: AppHandle, service_id: String) -> Result<ServiceStatus, String> {
    let service = find_service(&app, &service_id)?;
    run_shell(&service.stop_command)?;
    Ok(check_service(&service))
}

#[tauri::command]
fn show_main_window(app: AppHandle) -> Result<(), String> {
    show_main_window_inner(&app)
}

fn now_ts() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_default()
}

fn validate_config(config: &AppConfig) -> Result<(), String> {
    let mut seen_ids = HashSet::new();
    for service in &config.services {
        if service.id.trim().is_empty() {
            return Err("服务 id 不能为空".into());
        }
        if service.id.parse::<u64>().ok().filter(|id| *id > 0).is_none() {
            return Err(format!("服务 {} 的 id 必须是唯一数字", service.name));
        }
        if !seen_ids.insert(service.id.clone()) {
            return Err(format!("存在重复服务 id: {}", service.id));
        }
        if service.name.trim().is_empty() {
            return Err("服务名称不能为空".into());
        }
        if service.start_command.trim().is_empty() {
            return Err(format!("服务 {} 缺少启动命令", service.name));
        }
        if service.stop_command.trim().is_empty() {
            return Err(format!("服务 {} 缺少停止命令", service.name));
        }
        if service.check_command.trim().is_empty() {
            return Err(format!("服务 {} 缺少检测命令", service.name));
        }
    }
    Ok(())
}

fn collect_statuses(config: &AppConfig) -> Vec<ServiceStatus> {
    config.services.iter().map(check_service).collect()
}

fn check_service(service: &ServiceConfig) -> ServiceStatus {
    let checked_at = now_ts();
    match run_shell_allow_failure(&service.check_command) {
        Ok(output) => {
            let trimmed = output.trim();
            if trimmed == "1" {
                ServiceStatus {
                    service_id: service.id.clone(),
                    state: "running".into(),
                    summary: "运行中".into(),
                    command_output: output,
                    checked_at,
                }
            } else {
                ServiceStatus {
                    service_id: service.id.clone(),
                    state: "stopped".into(),
                    summary: "未检测到运行".into(),
                    command_output: output,
                    checked_at,
                }
            }
        }
        Err(error) => ServiceStatus {
            service_id: service.id.clone(),
            state: "error".into(),
            summary: "检测命令执行失败".into(),
            command_output: error,
            checked_at,
        },
    }
}

fn run_shell(command: &str) -> Result<String, String> {
    let output = Command::new("/bin/zsh")
        .args(["-lc", command])
        .output()
        .map_err(|err| format!("执行 shell 失败: {}", err))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if output.status.success() {
        Ok(stdout)
    } else if stderr.is_empty() {
        Err(format!("命令执行失败，退出码 {:?}", output.status.code()))
    } else {
        Err(stderr)
    }
}

fn run_shell_allow_failure(command: &str) -> Result<String, String> {
    let output = Command::new("/bin/zsh")
        .args(["-lc", command])
        .output()
        .map_err(|err| format!("执行 shell 失败: {}", err))?;

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();

    if output.status.success() {
        Ok(stdout)
    } else if stdout.is_empty() && stderr.is_empty() {
        Err(format!("命令执行失败，退出码 {:?}", output.status.code()))
    } else if !stdout.is_empty() {
        Ok(stdout)
    } else {
        Err(stderr)
    }
}

fn current_config(app: &AppHandle) -> Result<AppConfig, String> {
    let state = app.state::<AppState>();
    state
        .config
        .lock()
        .map(|config| config.clone())
        .map_err(|err| err.to_string())
}

fn find_service(app: &AppHandle, service_id: &str) -> Result<ServiceConfig, String> {
    let config = current_config(app)?;
    config
        .services
        .iter()
        .find(|service| service.id == service_id)
        .cloned()
        .ok_or_else(|| format!("未找到服务: {}", service_id))
}

fn read_or_initialize_config(app: &AppHandle) -> Result<AppConfig, String> {
    let config_path = config_path(app)?;
    if config_path.exists() {
        let raw = fs::read_to_string(&config_path)
            .map_err(|err| format!("读取配置失败 {}: {}", config_path.display(), err))?;
        let parsed: AppConfig = match serde_json::from_str(&raw) {
            Ok(config) => config,
            Err(_) => {
                let legacy: LegacyAppConfig = serde_json::from_str(&raw)
                    .map_err(|err| format!("解析配置失败 {}: {}", config_path.display(), err))?;
                let migrated: AppConfig = legacy.into();
                write_config(app, &migrated)?;
                migrated
            }
        };
        let mut hydrated = hydrate_default_services_if_needed(app, parsed)?;
        let changed = normalize_service_ids(&mut hydrated);
        validate_config(&hydrated)?;
        if changed {
            write_config(app, &hydrated)?;
        }
        return Ok(hydrated);
    }

    let mut default_config = AppConfig::default();
    normalize_service_ids(&mut default_config);
    write_config(app, &default_config)?;
    Ok(default_config)
}

fn write_config(app: &AppHandle, config: &AppConfig) -> Result<(), String> {
    let config_path = config_path(app)?;
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("创建配置目录失败 {}: {}", parent.display(), err))?;
    }

    let content = serde_json::to_string_pretty(config)
        .map_err(|err| format!("序列化配置失败: {}", err))?;
    fs::write(&config_path, content)
        .map_err(|err| format!("写入配置失败 {}: {}", config_path.display(), err))
}

fn config_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|err| format!("解析应用配置目录失败: {}", err))?;
    Ok(dir.join(CONFIG_FILE_NAME))
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'\''"#))
}

fn load_default_config_from_toml() -> Result<AppConfig, String> {
    toml::from_str::<AppConfig>(DEFAULT_SERVICES_TOML)
        .map_err(|err| format!("解析 default_services.toml 失败: {}", err))
}

fn hydrate_default_services_if_needed(app: &AppHandle, config: AppConfig) -> Result<AppConfig, String> {
    if !config.services.is_empty() {
        return Ok(config);
    }

    let mut defaults = load_default_config_from_toml()?;
    defaults.launch_at_login = config.launch_at_login;
    write_config(app, &defaults)?;
    Ok(defaults)
}

fn normalize_service_ids(config: &mut AppConfig) -> bool {
    let mut changed = false;
    let mut used_ids = HashSet::<u64>::new();
    let mut max_id = 0_u64;

    for service in &config.services {
        if let Ok(id) = service.id.trim().parse::<u64>() {
            if id > 0 {
                max_id = max_id.max(id);
            }
        }
    }

    let mut next_id = if max_id == 0 { 1 } else { max_id + 1 };

    for service in &mut config.services {
        let parsed = service.id.trim().parse::<u64>().ok();
        let keep_existing = matches!(parsed, Some(id) if id > 0 && !used_ids.contains(&id));

        if keep_existing {
            used_ids.insert(parsed.unwrap());
            continue;
        }

        while used_ids.contains(&next_id) {
            next_id += 1;
        }

        service.id = next_id.to_string();
        used_ids.insert(next_id);
        next_id += 1;
        changed = true;
    }

    changed
}

fn launch_at_login_supported() -> bool {
    cfg!(target_os = "macos")
}

fn apply_launch_at_login(enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if enabled {
            write_macos_launch_agent()
        } else {
            remove_macos_launch_agent()
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = enabled;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn write_macos_launch_agent() -> Result<(), String> {
    let plist_path = macos_launch_agent_path()?;
    if let Some(parent) = plist_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("创建 LaunchAgents 目录失败 {}: {}", parent.display(), err))?;
    }

    let executable = env::current_exe().map_err(|err| format!("读取当前可执行文件失败: {}", err))?;
    let working_dir = executable
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("/"));

    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <false/>
  <key>WorkingDirectory</key>
  <string>{}</string>
  <key>ProcessType</key>
  <string>Interactive</string>
</dict>
</plist>
"#,
        MACOS_LAUNCH_AGENT_ID,
        xml_escape(&executable.to_string_lossy()),
        xml_escape(&working_dir.to_string_lossy())
    );

    fs::write(&plist_path, plist)
        .map_err(|err| format!("写入开机启动配置失败 {}: {}", plist_path.display(), err))
}

#[cfg(target_os = "macos")]
fn remove_macos_launch_agent() -> Result<(), String> {
    let plist_path = macos_launch_agent_path()?;
    if plist_path.exists() {
        fs::remove_file(&plist_path)
            .map_err(|err| format!("删除开机启动配置失败 {}: {}", plist_path.display(), err))?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn macos_launch_agent_path() -> Result<PathBuf, String> {
    let home = env::var("HOME").map_err(|err| format!("读取 HOME 失败: {}", err))?;
    Ok(PathBuf::from(home)
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{}.plist", MACOS_LAUNCH_AGENT_ID)))
}

#[cfg(target_os = "macos")]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn show_main_window_inner(app: &AppHandle) -> Result<(), String> {
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "主窗口不存在".to_string())?;
    window.show().map_err(|err| err.to_string())?;
    window.unminimize().map_err(|err| err.to_string())?;
    window.set_focus().map_err(|err| err.to_string())?;
    Ok(())
}

fn create_tray(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, TRAY_SHOW_ID, "显示面板", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, TRAY_QUIT_ID, "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;

    let mut tray = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Pipi Service Manager")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app: &AppHandle, event: MenuEvent| match event.id().as_ref() {
            TRAY_SHOW_ID => {
                let _ = show_main_window_inner(app);
            }
            TRAY_QUIT_ID => {
                let state = app.state::<AppState>();
                state.quitting.store(true, Ordering::SeqCst);
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray: &TrayIcon, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = show_main_window_inner(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }

    tray.build(app)?;

    Ok(())
}

fn create_app_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let app_name = app.package_info().name.clone();
    #[cfg(target_os = "macos")]
    let app_menu = Submenu::with_items(
        app,
        &app_name,
        true,
        &[
            &PredefinedMenuItem::about(app, None, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::services(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, Some(&format!("退出 {}", app_name)))?,
        ],
    )?;

    #[cfg(not(target_os = "macos"))]
    let file_menu = Submenu::with_items(
        app,
        "File",
        true,
        &[
            &PredefinedMenuItem::close_window(app, None)?,
            &PredefinedMenuItem::quit(app, Some(&format!("退出 {}", app_name)))?,
        ],
    )?;

    let edit = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    let zoom_in = MenuItem::with_id(app, MENU_ZOOM_IN_ID, "放大", true, Some("CmdOrCtrl+="))?;
    let zoom_out = MenuItem::with_id(app, MENU_ZOOM_OUT_ID, "缩小", true, Some("CmdOrCtrl+-"))?;
    let zoom_reset =
        MenuItem::with_id(app, MENU_ZOOM_RESET_ID, "实际大小", true, Some("CmdOrCtrl+0"))?;
    let view = Submenu::with_items(
        app,
        "View",
        true,
        &[
            &zoom_in,
            &zoom_out,
            &zoom_reset,
            #[cfg(target_os = "macos")]
            &PredefinedMenuItem::separator(app)?,
            #[cfg(target_os = "macos")]
            &PredefinedMenuItem::fullscreen(app, None)?,
        ],
    )?;

    let window_menu = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::maximize(app, None)?,
            #[cfg(target_os = "macos")]
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;

    let help_menu = Submenu::with_items(
        app,
        "Help",
        true,
        &[
            #[cfg(not(target_os = "macos"))]
            &PredefinedMenuItem::about(app, None, None)?,
        ],
    )?;

    Menu::with_items(
        app,
        &[
            #[cfg(target_os = "macos")]
            &app_menu,
            #[cfg(not(target_os = "macos"))]
            &file_menu,
            &edit,
            &view,
            &window_menu,
            &help_menu,
        ],
    )
}

fn apply_zoom(app: &AppHandle, target: f64) -> Result<(), String> {
    let clamped = target.clamp(MIN_ZOOM_FACTOR, MAX_ZOOM_FACTOR);
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "主窗口不存在".to_string())?;
    window.set_zoom(clamped).map_err(|err| err.to_string())?;

    let state = app.state::<AppState>();
    let mut zoom = state.zoom_factor.lock().map_err(|err| err.to_string())?;
    *zoom = clamped;
    Ok(())
}

fn zoom_in(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let current = *state.zoom_factor.lock().map_err(|err| err.to_string())?;
    apply_zoom(app, current + ZOOM_STEP)
}

fn zoom_out(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let current = *state.zoom_factor.lock().map_err(|err| err.to_string())?;
    apply_zoom(app, current - ZOOM_STEP)
}

fn zoom_reset(app: &AppHandle) -> Result<(), String> {
    apply_zoom(app, DEFAULT_ZOOM_FACTOR)
}

fn start_auto_services(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let config = {
            let state = app.state::<AppState>();
            let snapshot = match state.config.lock() {
                Ok(config) => config.clone(),
                Err(_) => return,
            };
            snapshot
        };

        for service in config.services.iter().filter(|service| service.auto_start) {
            let status = check_service(service);
            if status.state != "running" {
                let _ = run_shell(&service.start_command);
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .menu(|app| create_app_menu(app))
        .on_menu_event(|app, event| match event.id().as_ref() {
            MENU_ZOOM_IN_ID => {
                let _ = zoom_in(app);
            }
            MENU_ZOOM_OUT_ID => {
                let _ = zoom_out(app);
            }
            MENU_ZOOM_RESET_ID => {
                let _ = zoom_reset(app);
            }
            _ => {}
        })
        .setup(|app| {
            let config = read_or_initialize_config(app.handle())
                .map_err(|err| -> Box<dyn std::error::Error> { Box::new(std::io::Error::other(err)) })?;
            app.manage(AppState::new(config.clone()));
            apply_launch_at_login(config.launch_at_login)
                .map_err(|err| -> Box<dyn std::error::Error> { Box::new(std::io::Error::other(err)) })?;
            create_tray(app.handle())?;
            start_auto_services(app.handle().clone());
            Ok(())
        })
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            save_config,
            refresh_statuses,
            start_service,
            stop_service,
            show_main_window
        ])
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.app_handle().state::<AppState>();
                if !state.quitting.load(Ordering::SeqCst) {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
