# 內建播放器（libmpv）影音雙串流修復說明

> 專案：NoadYT-Desktop
> 日期：2026-12-04
> 狀態：修復已套用、Release 已建置（`NoadYT-Desktop_0.8.0_x64.msi`），待實機播片最終確認

---

## 一、播放架構：兩條 URL 如何接入 libmpv

YouTube DASH 把影片拆成兩條獨立串流：

1. **影像串流**（mp4，AV1 或 h264）→ 用 `loadfile <video_url>` 載入為「主檔案」
2. **音訊串流**（webm/opus）→ 主檔案載入成功後，用 `mpv audio-add <audio_url>` 以外掛音軌附加，再 `set aid=1` 選中它

流程（`src-tauri/src/main.rs` 的 `play_stream`）：

```
get_stream_url 取得兩條 URL（含 3 秒等待）
  → set wid（嵌入 Tauri 視窗）
  → loadfile 影像 URL
  → 讀 idle-active 驗證真的載入（失敗重試最多 3 次）
  → sleep 2s → audio-add 音訊 URL（失敗重試 5 次）
  → set aid=1, mute=false, volume=100
```

---

## 二、之前碰到的問題（兩個真正根因）

### 根因 1：`vo=gdi` 在這支 libmpv 裡不存在 → 畫面全黑

`src/pages/VideoPlayer.tsx` 原本傳 `vo: 'gdi'`。實測這支 `src-tauri/lib/libmpv-2.dll` 的 VO 清單裡**沒有 gdi**（只有 gpu、gpu-next、direct3d、null 等）。

詭異的是 `mpv_set_option_string("vo","gdi")` 回傳 rc=0（設定「成功」），但執行期才爆炸：

```
[Video output gdi not found!]
[Error opening/initializing the VO window.] → fatal
vo-configured=no, current-vo=null
```

結果：mpv 載入檔案成功、音訊也加了，但**影像輸出初始化失敗 → 黑畫面**，且整條播放鏈被 fatal 中斷。

### 根因 2：googlevideo 取流後 ~2 秒保護期回 403 → 檔案載不進去

實測同一條 URL：

| 取流後經過 | HTTP 狀態 |
|---|---|
| 0 / 0.5 / 1.0 / 1.5 秒 | **403** |
| 2.0 秒起 | 206 正常 |

`get_stream_url` 剛跑完 extractor 就把 URL 交給 `loadfile`，正好撞進這個窗口 → mpv 收到 403 → `-13 loading failed` → **主檔案載入失敗**。

連鎖反應：主檔案沒載入 → `audio-add` 必然失敗（沒有檔案可掛音軌，回 `error running command`）→ 影音皆無。這就是 `app.log` 裡 22:38 那次 `audio-add attempt 1~5 failed` 的真相。

---

## 三、已套用的修正（4 處）

| # | 檔案 | 修正內容 |
|---|---|---|
| 1 | `src/pages/VideoPlayer.tsx:511` | `vo: 'gdi'` → `vo: 'gpu'`（DLL 確認可用的 VO） |
| 2 | `src/pages/VideoPlayer.tsx`（571/574/581/973） | 診斷屬性 `video-vo` → `current-vo`（`video-vo` 不是 mpv 屬性，讀不到東西） |
| 3 | `src-tauri/src/main.rs:121`（`get_stream_url`） | URL 驗證通過後 `sleep 3000ms`，避開 403 保護窗口再交給 mpv |
| 4 | `src-tauri/src/main.rs`（`play_stream`） | `loadfile` 後改用 `idle-active`（flag）反覆確認是否真載入：200ms 後應為 false、1200ms 再確認仍 false 才算成功；失敗等 3 秒重試，最多 3 次，全失敗才回傳錯誤 |

驗證狀態：`cargo check`、`npx tsc --noEmit` 通過；rawmpv 實測 DASH 雙串流 → 無 403、`file-loaded`、`video-format=av1`、`audio-bitrate` 穩定 ~120 kbps（音訊有在流）。

---

## 四、一個曾誤導我們的「假問題」

中途看到 `audio-format = no`、`audio-samplerate = 0`、`[EOF reached.] mkv`，一度以為音訊死了。實際上：

- 這兩個屬性是**無效探測指標**——官方 mpv 在音訊正常播放時同樣顯示 `SR=[0] FMT=[no]`（屬性在 AO 起來前就讀了，或名稱本身不反映即時狀態）
- `EOF reached` 是 webm 的 Cues 在檔案尾端、demuxer 讀完整檔找索引的**正常行為**

決定性證據是改用 `audio-bitrate`：持續 110–131 kbps（正是 opus itag 251 的流量），加上音訊單獨測試出現 `audio=playing` —— 音訊鏈路本來就是通的。

---

## 五、總結

| | 之前 | 現在 |
|---|---|---|
| 畫面 | `vo=gdi` 不存在 → fatal → 黑畫面 | `vo=gpu` → AV1 正常解碼輸出 |
| 載入 | 取流後立即 loadfile 撞 403 → 影音全失 | 等 3 秒 + `idle-active` 驗證重試 → 穩定載入 |
| 音訊 | 並非真故障，是探測方式誤導 | 已證實 audio-add + wasapi 正常出聲 |

---

## 附錄：相關檔案

- `src-tauri/src/main.rs` — `get_stream_url`（3 秒等待）、`play_stream`（idle-active 驗證 + 重試）
- `src/pages/VideoPlayer.tsx` — mpv initialOptions（`vo:'gpu'`）、`current-vo` 診斷
- `src/lib/api.ts` — `playStream` / `getStreamUrl` 前端入口
- `libmpv-smoke/src/bin/rawmpv.rs` — 直接載 DLL 的取證工具（log-message、VO probe、audio-add、週期屬性探測）
- `src-tauri/lib/libmpv-2.dll` — 內建 libmpv（無 gdi VO、預設 gpu-next、含 wasapi/dav1d）
- `app.log` — 後端 debug log（BOOT / 播放事件時間線）
