//! 直接載入 libmpv-2.dll（繞過 wrapper），要求 log-message，抓載入失敗的真實錯誤文字。
//! 用法: cargo run --bin rawmpv -- <video_url> [audio_url] [--user-agent UA] [--seconds N]

use std::env;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr;
use std::thread;
use std::time::Duration;

type Create = unsafe extern "C" fn() -> *mut c_void;
type Free = unsafe extern "C" fn(*mut c_void);
type SetOptStr = unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int;
type Init = unsafe extern "C" fn(*mut c_void) -> c_int;
type Command = unsafe extern "C" fn(*mut c_void, *const *const c_char) -> c_int;
type ReqLog = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;
type WaitEvent = unsafe extern "C" fn(*mut c_void, f64) -> *const MpEvent;
type ErrStr = unsafe extern "C" fn(c_int) -> *const c_char;
type GetPropStr = unsafe extern "C" fn(*mut c_void, *const c_char) -> *const c_char;

#[repr(C)]
struct MpEvent {
    event: c_int,
    error: c_int,
    reply_userdata: u64,
    data: *mut c_void,
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut video = String::new();
    let mut audio = String::new();
    let mut ua = "Mozilla/5.0".to_string();
    let mut seconds: u64 = 8;
    let mut vo = "gdi".to_string();
    let mut referrer = "https://www.youtube.com".to_string();
    let mut probe_vo = false;
    let mut vo_only = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--user-agent" => {
                i += 1;
                ua = args[i].clone();
            }
            "--seconds" => {
                i += 1;
                seconds = args[i].parse().unwrap_or(8);
            }
            "--vo" => {
                i += 1;
                vo = args[i].clone();
            }
            "--referrer" => {
                i += 1;
                referrer = args[i].clone();
            }
            "--probe-vo" => probe_vo = true,
            "--vo-only" => vo_only = true,
            s if s.starts_with("http") && video.is_empty() => video = s.to_string(),
            s if s.starts_with("http") => audio = s.to_string(),
            _ => {}
        }
        i += 1;
    }
    if !probe_vo && !vo_only {
        assert!(!video.is_empty(), "need video url");
    }

    let dll = r"C:\Users\Aneter-MiniPC\NoadYT-Desktop\src-tauri\lib\libmpv-2.dll";
    let lib = unsafe { libloading::Library::new(dll) }.expect("load libmpv-2.dll");
    let mpv_create: Create = unsafe { *lib.get(b"mpv_create").unwrap() };
    let mpv_free: Free = unsafe { *lib.get(b"mpv_free").unwrap() };
    let mpv_set_option_string: SetOptStr = unsafe { *lib.get(b"mpv_set_option_string").unwrap() };
    let mpv_initialize: Init = unsafe { *lib.get(b"mpv_initialize").unwrap() };
    let mpv_command: Command = unsafe { *lib.get(b"mpv_command").unwrap() };
    let mpv_request_log_messages: ReqLog = unsafe { *lib.get(b"mpv_request_log_messages").unwrap() };
    let mpv_wait_event: WaitEvent = unsafe { *lib.get(b"mpv_wait_event").unwrap() };
    let mpv_error_string: ErrStr = unsafe { *lib.get(b"mpv_error_string").unwrap() };
    let mpv_get_property_string: GetPropStr = unsafe { *lib.get(b"mpv_get_property_string").unwrap() };
    let mpv_event_name = unsafe {
        let f: unsafe extern "C" fn(c_int) -> *const c_char =
            *lib.get(b"mpv_event_name").unwrap();
        f
    };

    unsafe {
        let h = mpv_create();
        assert!(!h.is_null());
        let c = |s: &str| CString::new(s).unwrap();
        // 與 app 相同的關鍵選項
        let vo_eff = if probe_vo { "help".to_string() } else { vo.clone() };
        println!("set vo={vo_eff} rc={}", mpv_set_option_string(h, c("vo").as_ptr(), c(&vo_eff).as_ptr()));
        let _ = mpv_set_option_string(h, c("hwdec").as_ptr(), c("no").as_ptr());
        let _ = mpv_set_option_string(h, c("force-window").as_ptr(), c("yes").as_ptr());
        let _ = mpv_set_option_string(h, c("keep-open").as_ptr(), c("yes").as_ptr());
        let _ = mpv_set_option_string(h, c("user-agent").as_ptr(), c(&ua).as_ptr());
        if !referrer.is_empty() {
            let _ = mpv_set_option_string(h, c("referrer").as_ptr(), c(&referrer).as_ptr());
        }
        let _ = mpv_set_option_string(
            h,
            c("stream-lavf-o").as_ptr(),
            c("reconnect=1,reconnect_streamed=1,reconnect_delay_max=5").as_ptr(),
        );
        let _ = mpv_set_option_string(h, c("demuxer-max-bytes").as_ptr(), c("50MiB").as_ptr());
        let _ = mpv_set_option_string(h, c("msg-level").as_ptr(), c("all=v").as_ptr());
        let _ = mpv_set_option_string(h, c("ao").as_ptr(), c("wasapi").as_ptr());
        let _ = mpv_set_option_string(h, c("pause").as_ptr(), c("no").as_ptr());
        let rc = mpv_initialize(h);
        println!("initialize rc={rc}");
        let rc = mpv_request_log_messages(h, c("v").as_ptr());
        println!("request_log_messages(v) rc={rc}");

        if probe_vo {
            // vo=help 會把可用 VO 列表印在 log 裡
            println!("probe: waiting for vo=help output...");
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(3) {
                let ev = mpv_wait_event(h, 0.2);
                if ev.is_null() || (*ev).event == 0 {
                    continue;
                }
                let name = CStr::from_ptr(mpv_event_name((*ev).event)).to_string_lossy();
                if name == "log-message" {
                    #[repr(C)]
                    struct LogMsg {
                        prefix: *const c_char,
                        text: *const c_char,
                        level: *const c_char,
                        log_level: c_int,
                    }
                    let m = &*((*ev).data as *const LogMsg);
                    let prefix = if m.prefix.is_null() { String::new() } else { CStr::from_ptr(m.prefix).to_string_lossy().into_owned() };
                    let text = if m.text.is_null() { String::new() } else { CStr::from_ptr(m.text).to_string_lossy().into_owned() };
                    let level = if m.level.is_null() { "?".to_string() } else { CStr::from_ptr(m.level).to_string_lossy().into_owned() };
                    println!("[{level}] {prefix}: {text}");
                }
            }
            let s = c("quit");
            let qargs = [s.as_ptr(), ptr::null()];
            let _ = mpv_command(h, qargs.as_ptr());
            return;
        }

        if vo_only {
            // 只初始化 VO（force-window=yes 會建窗），觀察 VO 是否可用
            println!("vo-only: waiting {seconds}s for VO init...");
            let start = std::time::Instant::now();
            while start.elapsed() < Duration::from_secs(seconds) {
                let ev = mpv_wait_event(h, 0.2);
                if ev.is_null() || (*ev).event == 0 {
                    continue;
                }
                let name = CStr::from_ptr(mpv_event_name((*ev).event)).to_string_lossy();
                if name == "log-message" {
                    #[repr(C)]
                    struct LogMsg {
                        prefix: *const c_char,
                        text: *const c_char,
                        level: *const c_char,
                        log_level: c_int,
                    }
                    let m = &*((*ev).data as *const LogMsg);
                    let prefix = if m.prefix.is_null() { String::new() } else { CStr::from_ptr(m.prefix).to_string_lossy().into_owned() };
                    let text = if m.text.is_null() { String::new() } else { CStr::from_ptr(m.text).to_string_lossy().into_owned() };
                    let level = if m.level.is_null() { "?".to_string() } else { CStr::from_ptr(m.level).to_string_lossy().into_owned() };
                    println!("[{level}] {prefix}: {text}");
                }
            }
            for p in ["vo-configured", "current-vo"] {
                let cp = c(p);
                let r = mpv_get_property_string(h, cp.as_ptr());
                if r.is_null() {
                    println!("prop {p} = <null>");
                } else {
                    let s = CStr::from_ptr(r).to_string_lossy();
                    println!("prop {p} = {s}");
                    mpv_free(r as *mut c_void);
                }
            }
            let s = c("quit");
            let qargs = [s.as_ptr(), ptr::null()];
            let _ = mpv_command(h, qargs.as_ptr());
            thread::sleep(Duration::from_millis(300));
            return;
        }

        let v = c(&video);
        let a = c(&audio);
        let f = c("loadfile");
        let r = c("replace");
        let args = [f.as_ptr(), v.as_ptr(), r.as_ptr(), ptr::null()];
        println!("loadfile rc={}", mpv_command(h, args.as_ptr()));

        // 模擬 play_stream：載入後添加外部音軌（DASH 分離串流）
        let mut audio_added = false;
        if !audio.is_empty() {
            thread::sleep(Duration::from_secs(2));
            let aa = c("audio-add");
            let aargs = [aa.as_ptr(), a.as_ptr(), ptr::null()];
            for attempt in 1..=5 {
                let rc = mpv_command(h, aargs.as_ptr());
                println!("audio-add attempt {attempt} rc={rc}");
                if rc == 0 {
                    audio_added = true;
                    break;
                }
                thread::sleep(Duration::from_millis(500));
            }
            let _ = audio_added;
        }

        let start = std::time::Instant::now();
        let mut got_endfile = false;
        let mut last_probe = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            // 每 2 秒探測音訊狀態
            if last_probe.elapsed() >= Duration::from_secs(2) {
                last_probe = std::time::Instant::now();
                let mut vals = Vec::new();
                for p in ["packet-audio-bitrate", "audio-bitrate", "aid", "time-pos"] {
                    let cp = c(p);
                    let r = mpv_get_property_string(h, cp.as_ptr());
                    if r.is_null() {
                        vals.push(format!("{p}=?"));
                    } else {
                        let s = CStr::from_ptr(r).to_string_lossy().into_owned();
                        vals.push(format!("{p}={s}"));
                        mpv_free(r as *mut c_void);
                    }
                }
                println!("probe t={:.1}s {}", start.elapsed().as_secs_f64(), vals.join(" "));
            }
            let ev = mpv_wait_event(h, 0.5);
            if ev.is_null() {
                continue;
            }
            let name = CStr::from_ptr(mpv_event_name((*ev).event)).to_string_lossy();
            match name.as_ref() {
                "log-message" => {
                    // mpv_event_log_message: {prefix, text, level, log_level}
                    #[repr(C)]
                    struct LogMsg {
                        prefix: *const c_char,
                        text: *const c_char,
                        level: *const c_char,
                        log_level: c_int,
                    }
                    let m = &*((*ev).data as *const LogMsg);
                    let prefix = if m.prefix.is_null() { String::new() } else { CStr::from_ptr(m.prefix).to_string_lossy().into_owned() };
                    let text = if m.text.is_null() { String::new() } else { CStr::from_ptr(m.text).to_string_lossy().into_owned() };
                    let level = if m.level.is_null() { "?".to_string() } else { CStr::from_ptr(m.level).to_string_lossy().into_owned() };
                    println!("[{level}] {prefix}: {text}");
                }
                "end-file" => {
                    #[repr(C)]
                    struct EndFile {
                        reason: c_int,
                        error: c_int,
                        playlist_entry_id: u64,
                        playlist_insert_id: u64,
                        playlist_insert_num_entries: c_int,
                    }
                    let e = &*((*ev).data as *const EndFile);
                    let err = CStr::from_ptr(mpv_error_string(e.error)).to_string_lossy().into_owned();
                    println!(
                        "end-file reason={} error={} ({})",
                        e.reason, e.error, err
                    );
                    got_endfile = true;
                }
                "file-loaded" => println!("file-loaded"),
                "video-reconfig" => println!("video-reconfig"),
                "audio-reconfig" => println!("audio-reconfig"),
                "playback-restart" => println!("playback-restart"),
                _ => {}
            }
            if got_endfile && (*ev).event == 7 {
                // end-file 後再收一下 log 就走
                thread::sleep(Duration::from_millis(300));
                while let Some(ev2) = (|| {
                    let e = mpv_wait_event(h, 0.1);
                    // mpv_wait_event 超時回傳 event=0 (MPV_EVENT_NONE)，永不為 null
                    if e.is_null() || (*e).event == 0 { None } else { Some(e) }
                })() {
                    let name = CStr::from_ptr(mpv_event_name((*ev2).event)).to_string_lossy();
                    if name == "log-message" {
                        #[repr(C)]
                        struct LogMsg {
                            prefix: *const c_char,
                            text: *const c_char,
                            level: *const c_char,
                            log_level: c_int,
                        }
                        let m = &*((*ev2).data as *const LogMsg);
                        let prefix = if m.prefix.is_null() { String::new() } else { CStr::from_ptr(m.prefix).to_string_lossy().into_owned() };
                        let text = if m.text.is_null() { String::new() } else { CStr::from_ptr(m.text).to_string_lossy().into_owned() };
                        let level = if m.level.is_null() { "?".to_string() } else { CStr::from_ptr(m.level).to_string_lossy().into_owned() };
                        println!("[{level}] {prefix}: {text}");
                    }
                }
                break;
            }
        }

        for p in ["video-format", "audio-format", "aid", "audio-samplerate", "audio-channels", "ao", "time-pos", "idle-active"] {
            let cp = c(p);
            let r = mpv_get_property_string(h, cp.as_ptr());
            if r.is_null() {
                println!("prop {p} = <null>");
            } else {
                let s = CStr::from_ptr(r).to_string_lossy();
                println!("prop {p} = {s}");
                mpv_free(r as *mut c_void);
            }
        }

        let s = c("quit");
        let qargs = [s.as_ptr(), ptr::null()];
        let _ = mpv_command(h, qargs.as_ptr());
        thread::sleep(Duration::from_millis(300));
    }
}
