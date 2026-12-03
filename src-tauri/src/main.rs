#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::env;
use std::path::Path;
use std::process::{Command, Stdio};
use tauri::command;
use tauri::Builder;
use tauri::Manager;
use tauri_plugin_libmpv::MpvExt;
use raw_window_handle::HasRawWindowHandle;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x08000000;

fn log_to_file(msg: &str) {
    let log_path = std::path::Path::new(r"C:\Users\Aneter-MiniPC\NoadYT-Desktop\app.log");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&log_path) {
        let timestamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let _ = writeln!(file, "[{}] {}", timestamp, msg);
    }
}

macro_rules! dlog {
    ($($arg:tt)*) => {{
        let msg = format!($($arg)*);
        eprintln!("{}", msg);
        log_to_file(&msg);
    }};
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchVideosInput {
    keyword: String,
    maxResults: Option<u32>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchVideosOutput {
    ok: bool,
    data: serde_json::Value,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchVideosResult {
    ok: bool,
    data: Vec<serde_json::Value>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamResult {
    path: String,
    audio_url: Option<String>,
    subtitles: Vec<SubtitleTrack>,
    /// 串流所需的 User-Agent（YouTube DASH 串流需要，否則 403/黑屏；下載檔案為 None）
    user_agent: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SubtitleTrack {
    language: String,
    name: String,
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetStreamUrlInput {
    video_id: String,
    resolution: Option<String>,
    subtitle_lang: Option<String>,
    player_type: Option<String>,
}

#[command]
fn get_stream_url(input: GetStreamUrlInput) -> Result<StreamResult, String> {
    dlog!("[DEBUG get_stream_url] START video_id={} resolution={:?} player_type={:?}", input.video_id, input.resolution, input.player_type);

    // 字幕語言（'none' = 不要字幕，Python 端不下載）
    let subtitle_mode = input.subtitle_lang.as_deref().unwrap_or("auto");
    // 解析度上限字串（auto / 1080 / 720 / 480 / 360）
    let res_arg = input.resolution.as_deref().unwrap_or("auto");

    // run19.py 同源取串流：Python 端用與外部播放器完全相同的 yt-dlp format 字串
    // （直播 LIVE_PREFER_30FPS、一般 bestvideo+bestaudio），回傳影像 URL + 音訊 URL + UA + 字幕
    let json_str = run_extractor(&["--stream", &input.video_id, subtitle_mode, res_arg])
        .map_err(|e| format!("取得串流失敗: {}", e))?;
    dlog!("[DEBUG get_stream_url] --stream OK, json_len={}", json_str.len());

    let parsed: serde_json::Value = extract_json_from_stdout(&json_str)
        .ok_or("no JSON in stream response")?;
    if parsed.get("ok").and_then(|v| v.as_bool()) != Some(true) {
        return Err(parsed.get("error").and_then(|v| v.as_str())
            .map(|s| format!("串流來源失敗: {}", s))
            .unwrap_or_else(|| "串流來源回傳錯誤".to_string()));
    }

    let video_url = parsed.get("video_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let audio_url = parsed.get("audio_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let user_agent = parsed.get("user_agent").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let _is_live = parsed.get("is_live").and_then(|v| v.as_bool()).unwrap_or(false);

    if video_url.is_empty() {
        return Err("串流來源未回傳影像 URL".to_string());
    }

    // googlevideo 對剛生成的 URL 有 ~2 秒保護期（期間任何請求都回 403），
    // 取流完成後先等過保護期再回傳，避免 play_stream 立即 loadfile 被拒。
    if video_url.starts_with("http") {
        dlog!("[DEBUG get_stream_url] wait 3s for googlevideo 403 window");
        std::thread::sleep(std::time::Duration::from_millis(3000));
    }

    // 字幕軌（本地 vtt 路徑）
    let mut subtitles: Vec<SubtitleTrack> = Vec::new();
    if let Some(subs_arr) = parsed.get("subtitles").and_then(|v| v.as_array()) {
        for sub in subs_arr {
            let language = sub.get("language").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let name = sub.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let path = sub.get("path").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !path.is_empty() {
                subtitles.push(SubtitleTrack { language, name, path });
            }
        }
    }

    let audio_url_opt = if audio_url.is_empty() { None } else { Some(audio_url) };
    dlog!("[DEBUG get_stream_url] STREAM video_url={} audio_url={} ua_len={}", video_url, audio_url_opt.as_deref().unwrap_or_default(), user_agent.len());

    Ok(StreamResult {
        path: video_url,
        audio_url: audio_url_opt,
        subtitles,
        user_agent: if user_agent.is_empty() { None } else { Some(user_agent) },
    })
}

/// 後端順序執行 command("loadfile") + command("audio-add")，
/// 由 mpv 保證正確順序，避免前端多次 IPC 呼叫的時序問題。
/// 音軌失敗不致命，至少還有影像播放。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayStreamInput {
    video_url: String,
    audio_url: Option<String>,
}

#[command]
fn play_stream(app: tauri::AppHandle, input: PlayStreamInput) -> Result<(), String> {
    dlog!("[DEBUG play_stream v2] START video_url_len={} audio_url_len={} audio_is_some={}",
        input.video_url.len(), input.audio_url.as_deref().unwrap_or("").len(),
        input.audio_url.is_some());

    let mpv = app.mpv();

    // 1. 自動獲取 WebView2 視窗句柄並設為 mpv wid
    if let Some(window) = app.get_webview_window("main") {
        if let Ok(raw) = window.raw_window_handle() {
            match raw {
                raw_window_handle::RawWindowHandle::Win32(handle) => {
                    let hwnd = handle.hwnd.get() as i64;
                    let _ = mpv.set_property("wid", &serde_json::json!(hwnd), "main");
                    dlog!("[DEBUG play_stream] set wid={} for window 'main'", hwnd);
                }
                _ => {}
            }
        }
    }

    // 2. loadfile 載入視頻串流（replace 模式清空舊 playlist）
    // googlevideo 在取流後短時間內會回 403：loadfile 命令本身會成功，但檔案快速失敗、
    // 核心回到 idle。以 idle-active 驗證載入是否真的成立，失敗則等過保護期後重試。
    let mut loaded = false;
    for attempt in 1..=3 {
        let args: Vec<serde_json::Value> = vec![
            serde_json::json!(input.video_url),
            serde_json::json!("replace"),
        ];
        mpv.command("loadfile", &args, "main")
            .map_err(|e| format!("loadfile failed: {}", e))?;

        // 載入啟動時 idle-active 會立刻變 false；快速失敗（403）則維持/回到 true
        std::thread::sleep(std::time::Duration::from_millis(200));
        let opening = matches!(
            mpv.get_property("idle-active".into(), "flag".into(), "main"),
            Ok(serde_json::Value::Bool(false))
        );
        if opening {
            // 再觀察 1.2 秒：若又回到 idle 表示載入快速失敗（如 403）
            std::thread::sleep(std::time::Duration::from_millis(1200));
            let still_playing = matches!(
                mpv.get_property("idle-active".into(), "flag".into(), "main"),
                Ok(serde_json::Value::Bool(false))
            );
            if still_playing {
                loaded = true;
                dlog!("[DEBUG play_stream v2] load OK on attempt {}", attempt);
                break;
            }
        }
        dlog!("[DEBUG play_stream v2] load attempt {} did not stick (可能 403 保護期)", attempt);
        if attempt < 3 {
            // 等過 403 保護期再重試
            std::thread::sleep(std::time::Duration::from_millis(3000));
        }
    }
    if !loaded {
        return Err("影片載入失敗：串流伺服器拒絕連線（URL 可能仍在保護期或已過期）".to_string());
    }

    // 3. 等待影片載入完成，再添加外部音軌
    // 使用 audio-add 命令（標準 mpv 方式），需在 loadfile 之後、影片載入後執行
    std::thread::sleep(std::time::Duration::from_millis(2000));
    
    if let Some(ref a) = input.audio_url {
        dlog!("[DEBUG play_stream v2] adding external audio via audio-add: len={}", a.len());
        
        // 使用 audio-add 命令添加外部音頻軌道
        // audio-add <url>
        let audio_args: Vec<serde_json::Value> = vec![
            serde_json::json!(a),
        ];
        
        // 嘗試多次，因為 mpv 可能還沒完全準備好
        for attempt in 1..=5 {
            let result = mpv.command("audio-add", &audio_args, "main");
            match result {
                Ok(_) => {
                    dlog!("[DEBUG play_stream v2] audio-add OK on attempt {}", attempt);
                    break;
                }
                Err(e) => {
                    dlog!("[DEBUG play_stream v2] audio-add attempt {} failed: {}", attempt, e);
                    if attempt < 5 {
                        std::thread::sleep(std::time::Duration::from_millis(500));
                    }
                }
            }
        }
    } else {
        dlog!("[DEBUG play_stream v2] no audio_url provided");
    }

    // 4. 確保外部音軌被選中、取消靜音、設定音量
    let _ = mpv.set_property("aid", &serde_json::json!(1), "main");
    let _ = mpv.set_property("mute", &serde_json::json!(false), "main");
    let _ = mpv.set_property("volume", &serde_json::json!(100), "main");

    dlog!("[DEBUG play_stream] done");

    Ok(())
}





/// 启动外部播放器
#[command]
fn play_with_external_player(video_path: String, audio_url: Option<String>, subtitle_paths: Vec<String>, player: String) -> Result<String, String> {
    use std::process::Command;

    dlog!("[DEBUG play_with_external_player] START player={} video_path={} audio_url={:?} subtitle_count={}", player, video_path, audio_url, subtitle_paths.len());

    // 根據播放器類型尋找對應的可執行檔路徑
    let exe = match player.as_str() {
        "mpv" => find_player_exe("mpv", &[
            r"C:\Program Files\mpv\mpv.exe",
            r"C:\Program Files (x86)\mpv\mpv.exe",
            "mpv.exe",
            "mpv",
        ]),
        "potplayer" => find_player_exe("potplayer", &[
            r"C:\Program Files\DAUM\PotPlayer\PotPlayer.exe",
            r"C:\Program Files\DAUM\PotPlayer\PotPlayerMini64.exe",
            r"C:\Program Files (x86)\DAUM\PotPlayer\PotPlayer.exe",
            r"C:\Program Files (x86)\DAUM\PotPlayer\PotPlayerMini64.exe",
            "PotPlayer.exe",
            "PotPlayerMini64.exe",
        ]),
        "vlc" => find_player_exe("vlc", &[
            r"C:\Program Files\VideoLAN\VLC\vlc.exe",
            r"C:\Program Files (x86)\VideoLAN\VLC\vlc.exe",
            "vlc.exe",
        ]),
        _ => return Err(format!("不支援的播放器: {}", player)),
    };

    let exe = exe.ok_or_else(|| format!("找不到 {} 播放器，請先安裝", player))?;
    dlog!("[DEBUG play_with_external_player] player={}, exe={}, video_path={}", player, exe, video_path);
    for (i, sub) in subtitle_paths.iter().enumerate() {
        dlog!("[DEBUG play_with_external_player] subtitle[{}]: {}", i, sub);
    }

    // 檢查影片檔案是否存在（僅限本地檔案，遠端 URL 不檢查）
    let is_remote_url = video_path.starts_with("http://") || video_path.starts_with("https://");
    if !is_remote_url && !Path::new(&video_path).exists() {
        dlog!("[DEBUG play_with_external_player] ERROR: video file not found: {}", video_path);
        return Err(format!("影片檔案不存在: {}", video_path));
    }
    dlog!("[DEBUG play_with_external_player] video file/URL OK: is_remote={}", is_remote_url);

    let mut cmd = Command::new(&exe);

    // 準備字幕參數
    let subs_args: Vec<String> = if is_remote_url {
        subtitle_paths.clone()
    } else {
        subtitle_paths.iter().map(|s| s.to_string().replace('\\', "/").to_string()).collect()
    };

    // PotPlayer: 影片路徑先加入，字幕用 /sub= 參數
    if player == "potplayer" {
        cmd.arg(&video_path);
        // PotPlayer 命令行不直接支援音訊軌跡，若有音訊 URL，嘗試附加
        if let Some(a) = &audio_url {
            cmd.arg(format!("/audiofile={}", a));
        }
        for sub in &subs_args {
            cmd.arg(format!("/sub={}", sub));
        }
    } else if player == "mpv" || player == "vlc" {
        cmd.arg(&video_path);
        // 音訊軌跡：mpv 用 --audio-file，VLC 用 --input-slave
        if let Some(a) = &audio_url {
            if player == "mpv" {
                cmd.arg("--audio-file").arg(a);
            } else {
                // vlc
                cmd.arg(format!("--input-slave={}", a));
            }
        }
        for sub in &subs_args {
            cmd.arg("--sub-file").arg(sub);
        }
    } else {
        cmd.arg(&video_path);
    }

    // 分離進程，不等待播放器關閉
    dlog!("[DEBUG play_with_external_player] spawning process...");
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()
        .map_err(|e| format!("無法啟動 {} 播放器: {}", player, e))?;
    dlog!("[DEBUG play_with_external_player] spawn OK");
    Ok(format!("{} 播放器已啟動", player))
}

/// 搜尋影片
#[command]
fn search_videos(input: SearchVideosInput) -> Result<SearchVideosOutput, String> {
    let json = run_extractor(&["--search", &input.keyword, &input.maxResults.unwrap_or(60).to_string()])?;
    let data: serde_json::Value = serde_json::from_str(&json).unwrap_or(serde_json::Value::Null);
    Ok(SearchVideosOutput {
        ok: true,
        data,
        error: None,
    })
}

/// 搜尋頻道
#[command]
fn search_channels(input: SearchVideosInput) -> Result<SearchVideosOutput, String> {
    let max_results = input.maxResults.unwrap_or(30).to_string();
    let json = run_extractor(&["--channels", &input.keyword, &max_results])?;
    let data: serde_json::Value = serde_json::from_str(&json).unwrap_or(serde_json::Value::Null);
    Ok(SearchVideosOutput {
        ok: true,
        data,
        error: None,
    })
}

/// 讀取二進制檔案
#[command]
fn read_binary_file(path: String) -> Result<Vec<u8>, String> {
    use std::fs;
    fs::read(&path).map_err(|e| format!("無法讀取檔案: {}", e))
}

/// 清除下載和字幕快取目錄
/// 遇到被其他程序佔用的檔案（os error 32）時跳過，不報錯
#[command]
fn clear_cache() -> Result<bool, String> {
    let temp_dir = env::temp_dir();
    let cache_dirs = vec![
        temp_dir.join("NoadYT-Desktop").join("downloads"),
        temp_dir.join("NoadYT-Desktop").join("subtitles"),
    ];
    let mut skipped = 0usize;
    for dir in &cache_dirs {
        if dir.exists() {
            for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
                let entry = entry.map_err(|e| e.to_string())?;
                let path = entry.path();
                if path.is_file() {
                    match std::fs::remove_file(&path) {
                        Ok(_) => {}
                        Err(e) => {
                            // 檔案被佔用時跳過（Windows sharing violation = error 32）
                            if e.raw_os_error() == Some(32) {
                                skipped += 1;
                            } else {
                                return Err(format!("無法刪除 {}: {}", path.display(), e));
                            }
                        }
                    }
                }
            }
        }
    }
    if skipped > 0 {
        dlog!("[DEBUG clear_cache] 有 {} 個檔案被佔用已跳過", skipped);
    }
    Ok(true)
}

/// 執行 Python 提取器
fn run_extractor(args: &[&str]) -> Result<String, String> {
    let py_path = if cfg!(debug_assertions) {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        std::path::Path::new(manifest_dir)
            .parent()
            .ok_or("failed to get parent of manifest dir")?
            .join("python")
            .join("youtube_extractor.py")
    } else {
        let exe_path = std::env::current_exe()
            .map_err(|e| format!("failed to get current exe path: {}", e))?;
        let dir = exe_path.parent().ok_or("failed to get exe parent directory")?;
        dir.join("resources").join("python").join("youtube_extractor.py")
    };

    if !py_path.exists() {
        return Err(format!("Python script not found: {}", py_path.display()));
    }

    let py_exe = find_python_exe()?;

    dlog!("[DEBUG run_extractor] py_exe={:?}, py_path={:?}, args={:?}", py_exe, py_path, args);

    let mut cmd = Command::new(&py_exe);
    cmd.arg(&py_path);
    for arg in args {
        cmd.arg(arg);
    }
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let output = cmd.output()
        .map_err(|e| format!("failed to run python: {}", e))?;

    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if output.status.success() {
        Ok(stdout.trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("Python extractor failed: {}", stderr))
    }
}

/// 提取 JSON 從 stdout
fn extract_json_from_stdout(stdout: &str) -> Option<serde_json::Value> {
    serde_json::from_str(stdout).ok()
}

/// 尋找播放器執行檔
fn find_player_exe(_player: &str, paths: &[&str]) -> Option<String> {
    // 優先檢查絕對路徑
    for path in paths {
        let p = Path::new(path);
        if p.exists() {
            return Some(path.to_string());
        }
    }
    // 如果路徑不含分隔符（如 "mpv.exe"），嘗試從 PATH 尋找
    for path in paths {
        if !path.contains('\\') && !path.contains('/') {
            let mut cmd = Command::new(path);
            cmd.arg("--version");
            cmd.stdout(Stdio::null());
            cmd.stderr(Stdio::null());
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            if cmd.spawn().is_ok() {
                return Some(path.to_string());
            }
        }
    }
    None
}

/// 尋找 Python 執行檔
fn find_python_exe() -> Result<String, String> {
    let possible_paths = [
        r"C:\Users\Aneter-MiniPC\AppData\Local\Programs\Python\Python311\python.exe",
        r"C:\Users\Aneter-MiniPC\AppData\Local\Programs\Python\Python312\python.exe",
        r"C:\Program Files\Python311\python.exe",
        r"C:\Program Files\Python312\python.exe",
        "python.exe",
        "python",
    ];
    for path in &possible_paths {
        let p = Path::new(path);
        if p.exists() {
            return Ok(path.to_string());
        }
        // 如果不含分隔符，嘗試從 PATH 尋找
        if !path.contains('\\') && !path.contains('/') {
            let mut cmd = Command::new(path);
            cmd.arg("--version");
            cmd.stdout(Stdio::null());
            cmd.stderr(Stdio::null());
            #[cfg(windows)]
            cmd.creation_flags(CREATE_NO_WINDOW);
            if cmd.spawn().is_ok() {
                return Ok(path.to_string());
            }
        }
    }
    Err("Python executable not found. Please install Python and add it to PATH.".to_string())
}

/// 播放视频输入参数（用于外部播放器模式）
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayVideoInput {
    video_id: String,
    player: String,
    subtitle_lang: String,
    max_resolution: String,
}

/// 启动外部播放器（使用 Python run19.py 完整逻辑）
#[command]
fn play_video_external(input: PlayVideoInput) -> Result<String, String> {
    dlog!("[DEBUG play_video_external] START video_id={} player={} subtitle_lang={} max_res={}",
        input.video_id, input.player, input.subtitle_lang, input.max_resolution);

    let args = vec![
        "--play",
        &input.video_id,
        &input.player,
        &input.subtitle_lang,
        &input.max_resolution,
    ];

    match run_extractor(&args) {
        Ok(_) => Ok(format!("已启动 {} 播放器", input.player)),
        Err(e) => Err(format!("播放失败: {}", e)),
    }
}

/// 播放器偵測結果（前端設定頁顯示）
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DetectPlayersOutput {
    vlc: Option<String>,
    mpv: Option<String>,
}

/// 偵測 VLC / MPV 主程式路徑（供設定頁顯示）
#[command]
fn detect_players() -> DetectPlayersOutput {
    let mpv = find_player_exe("mpv", &[
        r"C:\Program Files\mpv\mpv.exe",
        r"C:\Program Files (x86)\mpv\mpv.exe",
        "mpv.exe",
        "mpv",
    ]);
    let vlc = find_player_exe("vlc", &[
        r"C:\Program Files\VideoLAN\VLC\vlc.exe",
        r"C:\Program Files (x86)\VideoLAN\VLC\vlc.exe",
        "vlc.exe",
    ]);
    DetectPlayersOutput { vlc, mpv }
}

/// 以系統預設瀏覽器開啟 URL（設定頁「到 MPV 官網」等導引用）
#[command]
fn open_url(url: String) -> Result<bool, String> {
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", "start", "", &url])
            .spawn()
            .map(|_| true)
            .map_err(|e| format!("無法開啟瀏覽器: {}", e))
    }
    #[cfg(not(windows))]
    {
        let _ = &url;
        Ok(false)
    }
}

/// 退出应用程序（用于频道列表双击返回键退出）
#[command]
fn exit_app() -> Result<(), String> {
    std::process::exit(0);
}

/// 检查 Python 执行环境
#[command]
fn check_python_environment() -> Result<serde_json::Value, String> {
    let py_exe = find_python_exe();
    match py_exe {
        Ok(path) => {
            let version_output = Command::new(&path)
                .arg("--version")
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_else(|_| "unknown".to_string());
            Ok(serde_json::json!({
                "ok": true,
                "python_path": path,
                "version": version_output
            }))
        }
        Err(e) => Ok(serde_json::json!({
            "ok": false,
            "error": e
        })),
    }
}

/// 完整環境檢查（Python、必要套件、ffmpeg、播放器），一次回傳供設定頁「環境狀態」區塊顯示
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct EnvCheckOutput {
    python_ok: bool,
    python_path: Option<String>,
    python_version: Option<String>,
    packages: Vec<EnvPackageStatus>,
    ffmpeg_ok: bool,
    ffmpeg_path: Option<String>,
    vlc: Option<String>,
    mpv: Option<String>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct EnvPackageStatus {
    name: String,
    ok: bool,
}

const REQUIRED_PYTHON_PACKAGES: [&str; 3] = ["yt_dlp", "requests", "youtube_transcript_api"];

fn python_resources_dir() -> Option<std::path::PathBuf> {
    let exe_path = std::env::current_exe().ok()?;
    let dir = exe_path.parent()?;
    let resources = dir.join("resources");
    resources.exists().then_some(resources)
}

fn probe_python_package(py_exe: &str, package: &str) -> bool {
    let script = format!("import {package}; print('OK')");
    let mut cmd = Command::new(py_exe);
    cmd.arg("-c").arg(&script);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output();
    match out {
        Ok(o) => o.status.success()
            && String::from_utf8_lossy(&o.stdout).contains("OK"),
        Err(_) => false,
    }
}

/// 完整環境檢查
#[command]
fn check_environment() -> EnvCheckOutput {
    let players = detect_players();
    // ffmpeg：dev 在專案 resources/ffmpeg，release 在 exe 同目錄 resources/ffmpeg
    let ffmpeg_path = if cfg!(debug_assertions) {
        let manifest_dir = env!("CARGO_MANIFEST_DIR");
        Some(std::path::Path::new(manifest_dir)
            .join("resources")
            .join("ffmpeg")
            .join("ffmpeg.exe"))
    } else {
        python_resources_dir().map(|r| r.join("ffmpeg").join("ffmpeg.exe"))
    };
    let ffmpeg_path = ffmpeg_path.filter(|p| p.exists());

    let py_exe = find_python_exe();
    let (python_ok, python_path, python_version, packages) = match py_exe {
        Ok(path) => {
            let version = {
                let mut cmd = Command::new(&path);
                cmd.arg("--version");
                #[cfg(windows)]
                cmd.creation_flags(CREATE_NO_WINDOW);
                cmd.output()
            }
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "unknown".to_string());
            let pkgs = REQUIRED_PYTHON_PACKAGES
                .iter()
                .map(|name| EnvPackageStatus {
                    name: name.to_string(),
                    ok: probe_python_package(&path, name),
                })
                .collect();
            (true, Some(path), Some(version), pkgs)
        }
        Err(_) => (false, None, None, Vec::<EnvPackageStatus>::new()),
    };

    EnvCheckOutput {
        python_ok,
        python_path,
        python_version,
        packages,
        ffmpeg_ok: ffmpeg_path.is_some(),
        ffmpeg_path: ffmpeg_path.map(|p| p.to_string_lossy().into_owned()),
        vlc: players.vlc,
        mpv: players.mpv,
    }
}

/// 一鍵安裝缺的 Python 套件（pip install yt-dlp requests youtube-transcript-api）
#[command]
fn install_python_deps() -> Result<String, String> {
    let py_exe = find_python_exe()
        .map_err(|e| format!("找不到 Python：{}（請先安裝 Python 並加入 PATH）", e))?;
    // 先探測缺哪些套件，全齊則無需安裝
    let missing: Vec<String> = REQUIRED_PYTHON_PACKAGES
        .iter()
        .filter(|name| !probe_python_package(&py_exe, name))
        .map(|s| s.to_string())
        .collect();
    if missing.is_empty() {
        return Ok("所有必要套件已安裝".to_string());
    }
    let pkg_names = ["yt-dlp", "requests", "youtube-transcript-api"];
    let args: Vec<String> = vec![
        "-m".to_string(),
        "pip".to_string(),
        "install".to_string(),
        "--upgrade".to_string(),
        pkg_names.iter().map(|s| s.to_string()).collect(),
    ];
    let mut pip_cmd = Command::new(&py_exe);
    pip_cmd.args(&args);
    #[cfg(windows)]
    pip_cmd.creation_flags(CREATE_NO_WINDOW);
    let out = pip_cmd.output()
        .map_err(|e| format!("執行 pip 失敗: {}", e))?;
    let status = out.status.code().unwrap_or(-1);
    if status == 0 {
        Ok(format!("已安裝：{}", missing.join("、")))
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        Err(format!(
            "pip 安裝失敗（{}）：{}",
            status,
            format!("{}{}", stdout, stderr).lines().take(5).collect::<Vec<_>>().join(" ")
        ))
    }
}

/// 写入日志（前端调用）
#[command]
fn write_log(message: String) -> Result<bool, String> {
    log_to_file(&message);
    Ok(true)
}

/// 获取频道视频列表
#[command]
fn get_channel_videos(channel_url: String, max_videos: Option<u32>) -> Result<SearchVideosOutput, String> {
    let max_v = max_videos.unwrap_or(40).to_string();
    let args = vec!["--channel-videos", &channel_url, &max_v];
    let json = run_extractor(&args)?;
    let data: serde_json::Value = serde_json::from_str(&json).unwrap_or(serde_json::Value::Null);
    Ok(SearchVideosOutput {
        ok: true,
        data,
        error: None,
    })
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_libmpv::init())
        .on_page_load(|webview, payload| {
            // 頁面載入完成（Finished）再顯示視窗。
            // 注意：webview 初始化完成前呼叫 show() 會被 wry 蓋掉（實測 0.2s 時的
            // show() 回傳 Ok 但視窗仍隱藏），所以延遲 400ms（初始化已完成）再 show。
            if webview.label() == "main"
                && matches!(payload.event(), tauri::webview::PageLoadEvent::Finished)
            {
                let webview = webview.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    // 用 window_ref()（Window::show 路徑）而非 webview.show()（wry dispatcher）：
                    // 實測 dispatcher 路徑的 show() 在此版本不生效，Window::show 才有效
                    let r = webview.window_ref().show();
                    dlog!("[BOOT] page_load(Finished)+400ms window.show()={}",
                        if r.is_ok() { "ok" } else { "ERR" });
                });
            }
        })
        .setup(|app| {
            // 啟動時視窗維持隱藏（config visible:false）：
            // 透明視窗 + WebView2 未上色前，桌面會透出來（反白）。
            dlog!("[BOOT] setup: main 視窗已建立（隱藏狀態），等待頁面載入完成再顯示");
            if let Some(window) = app.get_webview_window("main") {
                // 安全網：前端 5 秒內沒載入完成（JS 掛掉/載入失敗）就強制顯示，
                // 避免視窗永遠藏起來關不掉。
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(5));
                    match window.is_visible() {
                        Ok(false) => {
                            dlog!("[BOOT] 5s 內前端未載入，安全網強制顯示視窗");
                            let _ = window.show();
                        }
                        _ => {}
                    }
                });
            }
            Ok(())
        })
        // 關閉安全網：libmpv plugin 在視窗關閉時會 prevent_close 並背景 destroy mpv 實例；
        // 若內建播放器播放失敗/卡住導致 destroy 阻塞，視窗將永遠關不了。
        // 這裡另起一個守護線程：正常關閉時程序先結束、線程隨之消失；
        // 若 N 秒後程序仍活着（即 destroy 卡住），強制結束整個 APP。
        .on_window_event(|_window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                const FORCE_QUIT_AFTER_SECS: u64 = 8;
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(FORCE_QUIT_AFTER_SECS));
                    eprintln!("[NoadYT] 視窗關閉後程序仍未結束，強制退出（libmpv destroy 卡住的安全網）");
                    std::process::exit(0);
                });
            }
        })
        .invoke_handler(tauri::generate_handler![
            search_videos,
            search_channels,
            get_stream_url,
            play_stream,
            play_with_external_player,
            play_video_external,
            detect_players,
            open_url,
            clear_cache,
            check_python_environment,
            check_environment,
            install_python_deps,
            write_log,
            read_binary_file,
            get_channel_videos,
            exit_app,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
