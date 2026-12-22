# Raspberry Pi 5 電子紙狀態顯示程式 Design Doc

## 1. 目標與範圍

### 1.1 專案目標

本文件定義一支以 Rust 撰寫、運行於 Raspberry Pi 5 的 1-bit 電子紙（128×250）狀態顯示程式 `epaper-status` 的架構與規格。程式採用事件驅動的 Model-View-Update（MVU）架構、compile-time 驗證的 CSS Grid Template 版面系統，以及無硬體依賴的 PBM 位元級 snapshot 測試，透過 `--screen` 切換監控畫面（首期提供 `offline-update` 與 `remote-upload`）。

### 1.2 非目標與安全限制

- 開發與測試期間**禁止**對真實車輛或真實 AWS IoT broker 發送任何指令，所有協定與狀態機測試一律使用假資料與記憶體內 fake transport。
- 憑證、金鑰、SSH 密碼與 MQTT Client ID **不可寫死或 commit** 到版控；敏感設定一律透過環境變數或 untracked `local.mk`（部署時寫入權限 `0600` 的 `EnvironmentFile`）注入。

---

## 2. 系統整體架構

### 2.1 分層與模組規劃

```text
epaper-pi5-2nd/
├── Cargo.toml
├── Makefile
├── local.mk                  # untracked：Pi 主機、SSH 設定與部署環境變數
├── .cargo/config.toml        # aarch64-unknown-linux-gnu linker 設定
├── docs/
│   └── design.md
├── tests/
│   └── fixtures/             # 經人工檢視核可的 *.pbm snapshot
└── src/
    ├── main.rs               # CLI 解析、tracing 初始化、啟動對應 screen 與 DisplayLoop
    ├── cli.rs                # clap 參數定義與啟動驗證
    ├── frame.rs              # 250x128 1-bit Frame、旋轉 90/270、PBM P4 編解碼
    ├── grid.rs               # compile-time grid-template-areas 切分器
    ├── display_loop.rs       # 單飛 EPD 刷新迴圈（debounce、max-wait、diff、關機清白）
    ├── epd/
    │   ├── mod.rs            # Display trait（供測試 mock 與真實硬體切換）
    │   └── rp1.rs            # Pi 5 spidev0.0 + pinctrl-rp1 GPIO 驅動
    └── screens/
        ├── mod.rs            # 畫面模組匯出（新增畫面不需改動既有畫面）
        ├── offline_update/
        │   ├── mod.rs        # Model / Msg / update / view（純函式）
        │   ├── report.rs     # TOML 更新報告反序列化與統計計算
        │   └── runtime.rs    # D-Bus、netlink、inotify 事件來源
        └── remote_upload/
            ├── mod.rs        # Model / Msg / Cmd / update / view（純函式）
            ├── store.rs      # 選用 hooks.toml 讀取與 roster.toml 原子持久化
            ├── protocol.rs   # MQTT topic/payload 編解碼、SN 驗證、狀態比對
            ├── sigv4.rs      # AWS IoT WSS SigV4 簽章（token 簽後附加）
            ├── transport.rs  # MqttTransport trait 與 WSS/MQTT 實作（支援測試 mock）
            └── runtime.rs    # 重連、訂閱分批、計時器與 roster 落盤協調
```

### 2.2 核心相依選型（支援零 sysroot `aarch64` 交叉編譯）

| 領域 | 選用 Crate | 選型理由 |
|---|---|---|
| 非同步執行期 | `tokio`、`tokio-util` | `select!`、`CancellationToken`、`spawn_blocking`、虛擬時鐘測試 |
| CLI 與序列化 | `clap`（derive + env）、`serde`、`toml`、`serde_json` | 統一 CLI/env 綁定與 TOML/JSON 處理 |
| 錯誤與日誌 | `thiserror`、`tracing`、`tracing-subscriber` | 結構化錯誤與分級日誌（不使用 `anyhow`） |
| 繪圖與字型 | `embedded-graphics` | 1-bit `DrawTarget` 與內建 ASCII `MonoFont` |
| 硬體介面 | `spidev`、`gpiocdev` | Linux SPI 與 GPIO chardev v2（支援依 label 找 `pinctrl-rp1`） |
| 本機事件源 | `zbus`、`rtnetlink`（+ `futures`）、`notify` | 純 Rust 非同步 D-Bus、Netlink、inotify，無需 C sysroot |
| MQTT / WSS / SigV4 | `tokio-tungstenite`（`rustls-tls-webpki-roots`）、`mqttbytes`、`hmac`、`sha2` | 純 Rust `rustls` 避免交叉編譯 OpenSSL；每次重連可直接重建 WS URL 重簽 SigV4 |
| 時間與 ID | `time`、`uuid`（v4） | RFC3339 UTC 解析與上傳 `requestId` 生成 |

### 2.3 程式慣例對齊

- **集合與型別**：使用 `BTreeMap` / `BTreeSet` 確保決定性順序，不使用 `HashMap` / `HashSet`。
- **錯誤處理**：在需要分支處理的模組邊界以 `thiserror` 定義錯誤 enum 與 `type Result<T>`，不使用 `anyhow`。
- **檔案持久化**：寫檔一律走原子流程（寫暫存檔 → `sync_all` → `rename` → sync 父目錄）。對於**冪等關鍵狀態**（如 `s3Upload` 發送前落盤）呼叫回傳 `Result` 的 `try_save`，失敗即中止發送；啟動載入僅對 `ErrorKind::NotFound` 降級為空狀態，檔案損毀時 fail-closed。
- **非同步模型**：常駐 task 以 `tokio::select!` 驅動，背景工作使用 `CancellationToken` 與 `drop_guard()` 收尾，SPI/GPIO 與檔案 fsync 包在 `spawn_blocking`，週期 timer 設定 `MissedTickBehavior::Delay`。
- **常數命名**：時間常數一律用 `Duration` 並依語意加後綴（`_TIMEOUT`、`_DEADLINE`、`_COOLDOWN`、`_PERIOD`）；重試次數常數使用 `usize` 並加 `_ATTEMPTS` 後綴。

---

## 3. 核心機制設計

### 3.1 MVU 純函式與單飛 `DisplayLoop` (`src/display_loop.rs`)

為避免在被動監聽型畫面（`offline-update`，無外部 `Cmd`）與雙向指令型畫面（`remote-upload`，需發送 MQTT 與排程計時器）之間強行套用過重的通用效應框架，架構採「**純函式 MVU ＋ 單飛顯示迴圈**」分層：

- **純函式核心**：每個畫面各自定義 `Model`、`Msg`、純函式 `update(model, msg)` 與純函式 `view(&model) -> Frame`。兩者皆無 I/O、不直接呼叫系統時鐘（時間戳記由 `runtime.rs` 透過 `Msg` 傳入）。新增畫面只需在 `src/screens/` 新增獨立模組並於 `main.rs`、`cli.rs` 註冊，完全不改動既有畫面。
- **單飛 `DisplayLoop`**：各畫面 runtime 透過 `tokio::sync::watch::Sender<Frame>` 將最新繪製結果送往共用的 `DisplayLoop`：
  1. **啟動首刷**：收到初始 `Frame` 後立即刷新一次。
  2. **Debounce 與防餓死**：後續變更啟動 `RENDER_DEBOUNCE_COOLDOWN = 500ms`，並搭配 `RENDER_MAX_WAIT_DEADLINE = 2s` 上限，避免高頻事件流導致畫面無限期不更新。
  3. **逐位元 Diff 與單飛 conflation**：到期時比對最新 `Frame` 與 `last_displayed_frame`，逐位元相同則略過；不同則於 `spawn_blocking` 執行一次硬體全刷。刷屏期間（2～4 秒）若有新 `Frame` 到達，僅由 `watch` channel 覆蓋保留最新一份，待本次刷新完成後再依 diff 決定是否補刷，杜絕 SPI/GPIO 競態且不阻塞事件迴圈。
  4. **錯誤與優雅關機**：若刷新回傳 `BUSY_TIMEOUT` 或 I/O 錯誤，記錄 `error!` 且不更新 `last_displayed_frame`（下次變更可重試）。收到 `SIGINT` / `SIGTERM` 時取消所有事件 task，並觸發傳入 `Display` 的 `Arc<AtomicBool>` 取消旗標（僅作用於 `render()` 的 `BUSY` 輪詢）；待背景執行緒交回 `Display` 後呼叫 `clear_and_sleep()`，後者**忽略取消旗標**並改以獨立短逾時（`SHUTDOWN_BUSY_TIMEOUT = 5s`）先等前一次 `BUSY` Low 再送全白與深睡（若仍卡死逾時則記 `warn!` 略過清白直接結束，不超過 systemd `TimeoutStopSec`）。

### 3.2 Compile-Time Grid Template View (`src/grid.rs`)

版面以 CSS `grid-template-areas` 風格的 ASCII 字元矩陣定義，並在 compile time 驗證合法性並切出各區塊 `Rect { x, y, width, height }`：

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

pub struct Grid<const N: usize> { /* 每個唯一區塊字元對應一個 Rect */ }

impl<const N: usize> Grid<N> {
    pub const fn parse<const ROWS: usize>(template: [&str; ROWS], width: u16, height: u16) -> Self { ... }
    pub const fn rect(&self, key: u8) -> Rect { ... } // 查不存在的 key 於編譯期 panic
}
```

- **Compile-time 檢查規則**（透過 `const fn` + `assert!`）：
  1. 列數與欄數皆大於 0 且不超過畫布尺寸（確保 `width > 0`、`height > 0`），每列長度一致且皆為 ASCII 可見字元。
  2. 每個區域以「`bounding_box 面積 == 該字元出現格數`」證明形成單一連續矩形（不可 L 型或分裂）。
- **等比例邊界公式**：以 `x(c) = (c * W) / COLS`、`y(r) = (r * H) / ROWS` 計算每個格子的起訖邊界（例如 6 欄切 250px 時，`x(0)=0, x(3)=125, x(6)=250`，左右兩欄 `aaa`/`bbb` 精確對半為 `125px / 125px`，無縫隙與溢位）。
- **字型**：全畫面採用 `embedded-graphics::mono_font::ascii` 純 ASCII 點陣字型，超寬文字依 `Rect.width` 自動截斷。

### 3.3 Frame、極性、旋轉與 PBM Snapshot 測試 (`src/frame.rs`)

- **邏輯畫布與極性**：
  - 邏輯畫布固定橫向 `250 × 128`，實作 `embedded_graphics::draw_target::DrawTarget<Color = BinaryColor>`。
  - 明確定義：`BinaryColor::On` = **黑（墨）**、`BinaryColor::Off` = **白（底色）**。
- **硬體打包與旋轉（4000 bytes）**：
  - 輸出至直向 `128 × 250` 面板 RAM（`0x11 [0x03]`：X 遞增 0..127、Y 遞增 0..249；`16 bytes/row × 250 rows = 4000 bytes`，MSB first，EPD RAM 極性為 **`0xFF` = 白、`0x00` = 黑**）：
    - `Rotation::Deg90`（預設，順時針 90°）：邏輯 `(x, y)` → 面板 `(px, py) = (127 - y, x)`
    - `Rotation::Deg270`（順時針 270°）：邏輯 `(x, y)` → 面板 `(px, py) = (y, 249 - x)`
- **PBM `P4` Snapshot 輸出（4096 bytes）**：
  - `Frame::to_pbm()` 輸出標準 binary PBM：`P4\n250 128\n` 加上 **`4096` bytes**（標準 P4 每列須補齊 8-bit 邊界：`ceil(250 / 8) = 32 bytes/row × 128 rows = 4096 bytes`，每列尾端 6 bits 補 0；PBM 極性為 `1 = 黑、0 = 白`）。
  - 測試時與 `tests/fixtures/<name>.pbm` 逐位元比對；設定 `UPDATE_SNAPSHOTS=1` 時輸出候選檔至 `tests/fixtures/<name>.pbm.new`（已列於 `.gitignore`），**必須經人工以圖片檢視器確認後才更名為 `.pbm` 納版**。

---

## 4. 硬體驅動規格 (`src/epd/`)

### 4.1 `Display` Trait 與介面腳位 (`src/epd/mod.rs`, `src/epd/rp1.rs`)

```rust
pub trait Display: Send + 'static {
    fn init(&mut self) -> Result<()>;
    fn render(&mut self, frame: &Frame, rotation: Rotation) -> Result<()>;
    fn clear_and_sleep(&mut self) -> Result<()>;
}
```

| 介面 / 訊號 | 規格 |
|---|---|
| SPI 裝置 | `/dev/spidev0.0`，Mode 0，4 MHz（`spidev` crate）；寫入 4000-byte frame 時分塊（每塊 `1024` bytes），避免逼近 Linux `spidev` 預設 `4096` bytes `bufsiz` 上限 |
| GPIO Chip | 掃描 `/dev/gpiochip*`，選取 label 為 `pinctrl-rp1` 的 chip（`gpiocdev` crate） |
| `RST` / `DC` | BCM 17（Output）/ BCM 25（Output，Low = Command，High = Data） |
| `BUSY` | BCM 24（Input，High = 忙碌中）；`render()` 以 10ms 輪詢搭配 `Instant` deadline（`BUSY_TIMEOUT = 15s`）與關機 `Arc<AtomicBool>` 取消旗標等待轉為 Low；`clear_and_sleep()` 忽略該取消旗標，改以 `SHUTDOWN_BUSY_TIMEOUT = 5s` 等待 |

> [!NOTE]
> 指令序列對應 SSD1680 相容 128×250 控制器；若實體面板為 122×250 可視區（6px 位於 RAM 邊緣外），可在 `Frame::to_epd_bytes` 依 `Rotation` 套用 6px 偏移微調，無需改動畫面邏輯。

### 4.2 指令序列

1. **硬體重設與初始化**：
   - 拉低 `RST`（10ms）→ 拉高 `RST`（10ms）→ 等待 `BUSY` Low。
   - 依序送出：
     - `0x12`（SW Reset，等待 `BUSY` Low）
     - `0x01` `[0xF9, 0x00, 0x00]`（Driver output control：250 MUX gates）
     - `0x11` `[0x03]`（Data entry mode：X inc, Y inc）
     - `0x44` `[0x00, 0x0F]`（Set RAM X start/end：0..15 = 128px）
     - `0x45` `[0x00, 0x00, 0xF9, 0x00]`（Set RAM Y start/end：0..249 = 250px）
     - `0x3C` `[0x05]`（Border waveform）
     - `0x21` `[0x00, 0x80]`（Display update control）
     - `0x18` `[0x80]`（Internal temperature sensor）
     - `0x4E` `[0x00]`（RAM X counter = 0）
     - `0x4F` `[0x00, 0x00]`（RAM Y counter = 0，等待 `BUSY` Low）
2. **顯示更新**：
   - 重設 RAM 指標 `0x4E [0x00]`、`0x4F [0x00, 0x00]`。
   - 送出 `0x24`（Write RAM）+ 4000 bytes 旋轉後資料（分塊傳輸）。
   - 送出 `0x22 [0xF7]`（Full update sequence）→ `0x20`（Master activation）→ 等待 `BUSY` Low。
3. **結束清白與睡眠**：
   - 送出全白 buffer（4000 bytes `0xFF`）執行一次顯示更新。
   - 送出 `0x10 [0x01]`（Deep sleep mode 1）。

---

## 5. CLI 介面設計 (`src/cli.rs`)

```text
epaper-status --screen <offline-update|remote-upload> [OPTIONS]

共用參數:
  --screen <offline-update|remote-upload>  選擇顯示畫面（必填）
  --rotate <90|270>                        面板旋轉角度 [default: 90]

offline-update 畫面參數:
  --target-ip <IPV4>                       要監控 ARP 狀態的目標 IP（screen=offline-update 時必填）
  --ota-report <PATH>                      更新報告路徑 [default: /massdata/ota/update-report.toml.tmp]
  --iface <NAME>                           監控 link 的網卡名稱 [default: eth0]

remote-upload 畫面參數（日常監看全由 clap / 環境變數餵入，不需設定檔）:
  --mqtt-host <HOST>                       AWS IoT broker host（env: AWS_IOT_ENDPOINT，必填）
  --aws-region <REGION>                    AWS region（env: AWS_REGION）[default: ap-northeast-1]
  --client-id <ID>                         MQTT Client ID（env: MQTT_CLIENT_ID，必填）
  --vehicle <SN>                           監控車輛 SN（可重複指定，至少 1 台，依輸入順序顯示）
  --hooks <PATH>                           選用：有特殊一次性 log 上傳授權時才提供的 TOML 檔
  --roster <PATH>                          執行檔專用的持久化名冊／結果檔路徑 [default: roster.toml]

AWS 憑證環境變數（由 runtime 讀取；缺漏時不於 CLI 層 crash-loop，改由畫面顯示 AUTH ERR placeholder）:
  AWS_ACCESS_KEY_ID / AWS_SECRET_ACCESS_KEY / AWS_SESSION_TOKEN（STS 臨時憑證選用）
```

---

## 6. 畫面 1：`offline-update` 規格

### 6.1 事件來源（先訂閱後查詢，杜絕啟動漏事件）

1. **D-Bus (`zbus`)**：
   - 連上 system bus，**先呼叫 `org.freedesktop.systemd1.Manager.Subscribe()`**（啟用 systemd 訊號廣播；D-Bus 重連後亦須重新呼叫），再以 `Manager::LoadUnit("offline-update.service")` 取得 unit object path（避免 unit 尚未載入時 `GetUnit` 回傳 `NoSuchUnit`）。
   - **先訂閱**該 unit 的 `PropertiesChanged` 訊號，**再讀取**初始 `ActiveState`。
2. **Netlink (`rtnetlink`)**：
   - **先訂閱** `RTMGRP_LINK` 與 `RTMGRP_NEIGH` multicast 群組，**再查詢** `--iface` 的初始 `ifindex`、link 狀態（依 `IFF_LOWER_UP` / `IFLA_OPERSTATE` 判斷實體連線）與 `--target-ip` 的初始 neighbor（ARP）表項。
   - 後續依 `RTM_NEWLINK`/`RTM_DELLINK` 動態追蹤 `--iface` 的 `ifindex`，過濾 `RTM_NEWNEIGH`/`RTM_DELNEIGH` 時同時比對 `ifindex` 與 `NDA_DST == --target-ip`。
   - **狀態優先序**：若 `--iface` link 為 DOWN（或網卡不存在），`ETHERNET` 直接顯示 `DOWN`（覆蓋 Linux neighbor table 可能殘留的 `STALE` 項目）；link UP 時，ARP 為 `REACHABLE`/`STALE`/`DELAY`/`PROBE` 顯示 `REACHABLE`，其餘或 `RTM_DELNEIGH`／無項目顯示 `UNREACH`。
3. **TOML 報告檔監看 (`notify` / inotify)**：
   - **先對** `--ota-report` 的父目錄註冊 inotify 監看，過濾目標檔名的 `Create`、`Modify`、`MovedTo`、`CloseWrite`、`Remove` 與 `MovedFrom` 事件（若父目錄啟動時不存在則記 `warn!` 並顯示無報告），**再讀取**一次初始檔案。
   - 檔案被刪除或移走（`Remove` / `MovedFrom` / `NotFound`）時清除為無報告（`NO REPORT`）；寫入中發生 TOML 解析失敗時記錄 `warn!` 並保留上一份有效報告，不中斷程式。

### 6.2 報告資料結構與統計

```rust
#[derive(Debug, PartialEq, Deserialize)]
pub struct UpdateReport {
    pub passed: u32,
    pub failed: u32,
    pub runs: Vec<UpdateRun>,
}

#[derive(Debug, PartialEq, Deserialize)]
pub struct UpdateRun {
    pub update_start: OffsetDateTime,
    pub update_end: OffsetDateTime,
    pub passed: bool,
    pub reason: Option<String>,
}
```

- **失敗比例**：`total = passed + failed`；有報告且 `total > 0` 時顯示 `"{failed}/{total}"`（如 `2/3`），無報告或 `total == 0` 顯示 `"--"`。
- **平均耗時**：取 `runs` 中所有 `update_end >= update_start` 的耗時平均；格式化為 `"{m}m{s:02}s"`（小於 1 分鐘為 `"{s}s"`，無有效紀錄顯示 `"--"`）。
- **最近 3 筆失敗**：由 `runs` 記錄 1-based 總序號 `#NN`（如 `#03`、`#02`），過濾 `!passed` 後取最後 3 筆（最新在最上），`reason: None` 顯示 `"unknown"`。

### 6.3 Grid Template 版面 (250×128)

```rust
const OFFLINE_UPDATE_GRID: [&str; 4] = [
    "aab", // a: 最近 3 筆失敗（#NN + 自動換行與懸掛縮排，超長補 ..）
    "aab", // b: 右側置中大字體 failed/total（例如 2/3）
    "aab",
    "cde", // 最底列三欄：c=AVERAGE、d=SERVICE、e=ETHERNET
];
```

- **區塊 `a`**（`FONT_6X10`）：每筆以 `#NN ` 開頭並對 `reason` 自動換行與懸掛縮排，超出區域高度時於最後一行尾端補 `..`；無失敗紀錄時顯示 `NO FAILURES`（無報告則 `NO REPORT`）。
- **區塊 `b`**（`FONT_10X20`）：置中顯示 `failed/total`（如 `2/3`）。
- **底列 `c` / `d` / `e`**（上排標籤 `FONT_6X10`，下排數值 `FONT_6X10` 粗體／雙描）：
  - `c`：`AVERAGE` + `1m35s` / `--`
  - `d`：`SERVICE` + `ACTIVE` / `INACTIVE` / `FAILED` / `ACTIVATING` / `UNKNOWN`（由 `ActiveState` 轉大寫對應）
  - `e`：`ETHERNET` + `REACHABLE` / `UNREACH` / `DOWN`

---

## 7. 畫面 2：`remote-upload` 規格

### 7.1 參數輸入與選用 `hooks.toml`

- **日常監看（不需設定檔）**：MQTT 連線參數與監控車輛清單（`--vehicle <SN>`）全由 `clap` / 環境變數餵入，不需為純監看車輛輸入 `VIN`。
- **特殊上傳授權（選用 `--hooks <PATH>`）**：僅在需要授權特定車輛執行一次性 log 上傳時提供 `hooks.toml`（可各自指定 `vin`、時間段與 `journal`/`vnd` 組合）。未傳 `--hooks` 即為純監看模式；若明確傳入 `--hooks <PATH>` 但檔案不存在或格式／驗證錯誤，則啟動 **fail-fast 報錯**，避免操作者誤以為授權生效：

```toml
[[uploads]]
sn = "ET0002"
vin = "VIN00000000000002"
since = "2026-12-19T00:00:00Z"     # RFC3339 UTC
until = "2026-12-19T06:00:00Z"     # RFC3339 UTC
dirs = ["journal", "vnd"]          # 選填，預設 ["journal", "vnd"]

[[uploads]]
sn = "ET0004"
vin = "VIN00000000000004"
since = "2026-12-19T02:00:00Z"
until = "2026-12-19T04:00:00Z"
dirs = ["journal"]                 # 只傳 /tmp/logs/journal
```

- **啟動驗證**：每台車的 `SN` 不可為空且不可包含 `+`、`#`、`/`；`--vehicle` 清單不可有重複 `SN`（重複則 fail-fast 報錯）；`uploads.sn` 不可重複且須存在於 `--vehicle` 清單中；`since < until`；`dirs` 非空且僅允許 `"journal"` / `"vnd"`（載入後正規化為 `BTreeSet<LogDir>`）。

### 7.2 持久化結果檔：`roster.toml`（僅由執行檔更新）

所有車輛的最後上線時間、觀測到的 VIN 與各個 hook 執行結果統一蒐集於 `roster.toml`，此檔案**完全由執行檔讀寫與原子更新**：

```toml
[vehicles.ET0001]
vin = "VIN00000000000001"              # 選填：由 probe 回覆或 hooks.toml 填入
last_online = "2026-12-19T06:00:00Z"   # 最近一次 probe 確認在線的 RFC3339 UTC

[vehicles.ET0002]
vin = "VIN00000000000002"
last_online = "2026-12-19T06:05:00Z"

[[hooks]]
sn = "ET0002"
request_id = "550e8400-e29b-41d4-a716-446655440000"
sent_at = "2026-12-19T06:05:00Z"
last_progress_at = "2026-12-19T06:12:00Z" # 選填：最近一次收到進度回覆的 RFC3339 UTC（供重啟推算 3h 逾時）
since = "2026-12-19T00:00:00Z"
until = "2026-12-19T06:00:00Z"
dirs = ["journal", "vnd"]
status = "accepted"                    # pending | accepted | completed | failed | waiting
reason = ""
```

- **啟動載入（Fail-Closed 保護）**：僅在 `ErrorKind::NotFound` 時記 `warn!` 並以空狀態啟動；若檔案存在但解析或 I/O 失敗，**拒絕啟動**，防止清零歷史紀錄而重送 `s3Upload`。合併時保留 `roster.toml` 中不在本次 `--vehicle` 的歷史紀錄。
- **重啟恢復未完成 Hook**：若本次 `hooks.toml` 對應的既有紀錄在 `roster.toml` 中為 `pending` 或 `accepted`，啟動時自動恢復該車的 `vres/#` 訂閱，並分別依 `sent_at`（2 分鐘）或 `last_progress_at.unwrap_or(sent_at)`（3 小時）推算剩餘逾時（時間差 clamp 至 `[0, timeout]` 防 Pi 5 未 NTP 校時負值；若已逾時則立即轉為 `failed`／`waiting`）。未列於本次 `hooks.toml` 的歷史紀錄不主動恢復訂閱。
- **去重與落盤策略**：
  - **發送前同步落盤**：當本次 `hooks.toml` 授權的車輛經 probe 確認 `Online` 時，以正規化鍵 `(sn, since: OffsetDateTime, until: OffsetDateTime, dirs: BTreeSet<LogDir>)` 比對 `[[hooks]]`；不存在時產生 UUID v4，先呼叫回傳 `Result` 的原子 `try_save` 寫入 `status = "pending"`，**確認成功後才 publish `s3Upload`**（`try_save` 失敗則記 `error!` 並中止本次發送，下次 probe 仍可重試；若 `try_save` 成功但 `publish` 失敗，維持 `pending` 由 2 分鐘 `accept timeout` 轉 `failed`，絕不重送以避免半寫入重複執行）。後續 hook 狀態與 `last_progress_at` 變更同樣立即原子落盤。
  - **`last_online` 批次落盤**：為避免 10+ 台車同時回覆 probe 造成 SD 卡連續 `fsync`，`last_online` 與 probe 觀測到的 `vin` 改為**每輪 probe 結束（或隨 hook 變更／優雅關機）批次原子寫入一次**。

### 7.3 MQTT / AWS IoT 協定規格（嚴格依規格實作）

#### 連線與 SigV4 簽章 (`src/screens/remote_upload/sigv4.rs`)

- **端點與 MQTT 3.1.1 傳輸層 (`transport.rs`)**：
  - 端點：`wss://<host>:443/mqtt`，WebSocket 握手帶 `Sec-WebSocket-Protocol: mqtt`；MQTT 3.1.1，QoS 1，`retain = false`，`clean_session = true`（`shortcut:` 斷線瞬間若遺失車端回覆，由 3 小時 `Waiting` 機制揭露），`keep_alive = 30s`。
  - **跨 Frame 串流解包**：維護 `BytesMut` 累積緩衝區，支援多 MQTT 封包合併於單一 WS binary frame 或單一 MQTT 封包跨越數個 WS frame。
  - **心跳與 QoS 1 確認**：每 `30s` 發送 `PINGREQ` 並設 `PING_TIMEOUT = 15s` 等待 `PINGRESP`（逾時視同半開斷線並重連）；收到入站 QoS 1 `PUBLISH` 立即回覆對應 `pkid` 的 `PUBACK`；發送 `SUBSCRIBE` 後逐一檢查 `SUBACK` 回傳碼，若出現 `0x80`（訂閱被拒）視為權限不足轉為 `ConnState::AuthError`。
- **憑證與 SigV4**：讀取 `AWS_ACCESS_KEY_ID`、`AWS_SECRET_ACCESS_KEY`、`AWS_SESSION_TOKEN`（選用）；region 預設 `ap-northeast-1`，service 固定 `iotdevicegateway`。
  1. Canonical Request：`GET`、Canonical URI `/mqtt`、Canonical `host` header 為 `<host>`（不含 `:443`）、Payload Hash 為空字串 SHA-256；Canonical Query 僅包含 `X-Amz-Algorithm`、`X-Amz-Credential`、`X-Amz-Date`、`X-Amz-SignedHeaders`（**不包含 `X-Amz-Expires` 與 `X-Amz-Security-Token`**）。
  2. 簽章完成後，若 `AWS_SESSION_TOKEN` 非空，再將 `&X-Amz-Security-Token=<percent_encoded>` 附加於最終 URL query 尾端。
- **重連與憑證過期**：
  - 每次建立或重連底層 WebSocket 都重新簽章 URL；非認證類斷線採指數退避（`RECONNECT_INITIAL_COOLDOWN = 2s` → `RECONNECT_MAX_COOLDOWN = 60s`）。斷線期間取消進行中的 probe 計時器（維持各車最後已知圖示，避免網路斷線誤判離線），重連並完成 `SUBACK` 後重啟首輪 probe。
  - 若啟動缺少 AWS 金鑰、WebSocket 握手收到 HTTP 403、MQTT `CONNACK` 回傳 Return Code 4/5、或 `SUBACK` 回傳 `0x80`，將 Model 轉為 `ConnState::AuthError`，顯示認證失敗 icon placeholder 畫面並停止重試，等待外部重啟。

#### 訂閱分批（每包最多 8 個 topic filter）

- 每個 `SUBSCRIBE` 封包最多 `8` 個 topic filter，全部 `SUBACK` 成功後啟動首輪 probe：
  - 所有車輛：`<SN>/public/status/online/v0`
  - **僅本次未授權上傳的車輛**：`<SN>/iov/remote-upload/vres/get-status/v1`
  - **本次 `hooks.toml` 授權上傳的車輛**：`<SN>/iov/remote-upload/vres/#`（已涵蓋 `vres/get-status/v1`，不重複訂閱）

#### Probe 狀態機

- **常數**：`PROBE_PERIOD = 600s`、`PROBE_TIMEOUT = 60s`、`PROBE_ATTEMPTS = 2`。
- **觸發時機**：
  1. 訂閱完成後立即執行第一輪，之後每 600 秒一輪（週期重探期間維持上一輪的在線圖示，避免畫面閃爍）。
  2. 收到 `<SN>/public/status/online/v0`（`{"vehicleId":"<SN>","action":"hello","data":{"barcode":"<SN>"}}`）時，**不直接判定在線**；若該車目前未在 probe 中則立即觸發一輪 probe，若正在 probe 中則標記 `reprobe_pending`（若本輪逾時則額外補送 1 次 60s 探測，不直接判離線）。
- **發布**：
  - Topic：`<SN>/iov/remote-upload/sreq/get-status/v1`
  - Payload：
    ```json
    {
      "timestamp": "<RFC3339 UTC>",
      "sn": "<SN>",
      "vin": "unknown",
      "action": "getStatus",
      "data": {
        "requester": "remoteUpload",
        "requestId": "probe-<boot>-<run>-<n>",
        "statusRequest": ""
      }
    }
    ```
  - `requestId` 刻意不用 UUID，並加上啟動隨機短碼 `<boot>` 防止跨重啟回覆碰撞。
- **回覆比對**：回覆格式 `{"sn":"<SN>","vin":"<VIN>","data":{"requestId":"..."}}`；topic 的 `<SN>`、payload 的 `sn` 與當輪任一已發送 attempt 的 `requestId` 三者相符才判定 `Online`（同時記錄 `vin` 與 `last_online`）。一輪最多送 2 次、各等 60 秒，皆未回覆判定 `Offline`。

#### 一次性 Log 上傳狀態機

- **常數**：`UPLOAD_ACCEPT_TIMEOUT = 120s`（2 分鐘）、`UPLOAD_STALL_TIMEOUT = 10800s`（3 小時）。
- **觸發時機**：每次 probe 確認某車為 `Online` 時，檢查該車是否在本次 `hooks.toml` 授權清單中且 `roster.toml` 尚無對應正規化鍵紀錄；符合則立即執行「原子 `try_save(pending)` → 發布 `s3Upload`」。
- **發布**：
  - Topic：`<SN>/iov/remote-upload/sreq/upload-file/v1`
  - Payload：
    ```json
    {
      "timestamp": "<RFC3339 UTC>",
      "sn": "<SN>",
      "vin": "<VIN>",
      "action": "s3Upload",
      "data": {
        "requester": "remoteUpload",
        "requestId": "<uuid v4>",
        "logStartTime": "<since>",
        "logEndTime": "<until>",
        "sourceDirectories": [
          {"path": "/tmp/logs/journal"},
          {"path": "/tmp/logs/vnd"}
        ]
      }
    }
    ```
  - `sourceDirectories` 依該車 `hooks.toml` 的 `dirs` 產生：`journal` → `/tmp/logs/journal`、`vnd` → `/tmp/logs/vnd`。
- **回覆處理**（`<SN>/iov/remote-upload/vres/<suffix>`，格式 `{"sn":..,"vin":..,"data":{"requestId":..,"reason":..,"message":..}}`，須同時校驗 `topic <SN> == payload.sn` 與 `data.requestId`，且僅在現狀為 `Pending`/`Accepted`/`Waiting` 時受理；`Completed` 與 `Failed` 皆為終態，遲到回覆一律忽略）：
  - `upload-file-list/v1`、`upload-file-status/v1` → `Accepted`（更新 `last_progress_at` 並重設 3 小時 stall 計時器）。
  - `upload-file-completed/v1` → `Completed`（終態）。
  - `upload-file-incomplete/v1` → 若 `data.reason` 或 `data.message` 為 `"partialSuccess"` 或 `"duplicate job id"` 則轉為 `Accepted`（更新 `last_progress_at` 並重設 3 小時 stall 計時器），其餘轉為 `Failed`（終態，記錄 `reason` 或 `message`）。
- **逾時轉換**：
  - 送出後 2 分鐘仍為 `Pending` → 轉為 `Failed`（終態，`reason = "accept timeout"`）。
  - 已為 `Accepted` 但 3 小時未收到任何進度訊息 → 轉為 `Waiting`（畫面顯示 `WAIT`，若後續收到遲到進度／完成回覆仍可恢復）。

### 7.4 Grid Template 版面（250×128，4 列對稱骨架）

採用 6 欄 × 4 列 Grid Template，與 `offline-update` 共享「上方 96px 內容區＋最底 32px 三欄 KPI 條」的視覺比例：

```rust
const REMOTE_UPLOAD_GRID: [&str; 4] = [
    "aaabbb", // a: 左欄車輛 1~5 (125x96)；b: 右欄車輛 6~10 (125x96)
    "aaabbb",
    "aaabbb",
    "ccddee", // 最底列三欄 (83/83/84 x 32)：c=ONLINE、d=UPLOAD、e=MQTT
];
```

- **左右兩欄 `a` / `b`**（依 `--vehicle` CLI 輸入順序、欄優先填入；無框線留白、每列單行橫向排列）：
  1. **前置方點 `▪`**：本次 `hooks.toml` 授權一次性 log 上傳的車輛顯示 3×3 方點，未授權留白。
  2. **車輛 `SN`**（`FONT_6X10`）：最寬顯示 8 字元，超長保留尾碼（如 `..000012`）避免共同前綴遮蔽辨識度。
  3. **連線狀態圖示（13×10 1-bit 四格訊號條）**：四格滿格實心條 = `Online`、左上 `×`＋四格底線 = `Offline`、兩格矮條＋兩格底線點 = `Probing / Unknown`。
  4. **上傳狀態短文字**（僅對應本次 `hooks.toml` 授權的 hook；未授權、或已授權但尚未送出 `s3Upload` 前顯示 `--`）：`PEND`、`RUN`、**`DONE`**（粗體）、**`FAIL`**（粗體）、`WAIT`。
- **截斷規則**：總車數 `<= 10` 全顯；超過 10 台顯示前 9 台，右欄第 5 列顯示 `MORE +<total - 9>`。
- **最底列 `c` / `d` / `e`**（上排標籤 `FONT_6X10`，下排數值 `FONT_6X10` 粗體）：
  - `c`：`ONLINE` + `on/total`（如 `7/14`；`AuthError` 時顯示 `--`）
  - `d`：`UPLOAD` + `completed/authorized`（無授權車輛或 `AuthError` 時顯示 `--`）
  - `e`：`MQTT` + `ACTIVE` / `CONNECT` / 反白 **`AUTH ERR`**
- **驗證失敗 Placeholder 畫面（`ConnState::AuthError`）**：
  - 當憑證缺漏、過期（HTTP 403 / `CONNACK` 4/5）或訂閱遭拒（`SUBACK` `0x80`）時，上方內容區（合併 `a`＋`b`，`250 × 96` px）不顯示過期車輛清單，改為置中繪製 **1-bit 鎖頭／鑰匙警示圖示（24×24 點陣圖）**＋粗體標題 **`AWS AUTH FAILED`**＋提示副標 `REFRESH CREDENTIALS`，底列維持 `ONLINE --`、`UPLOAD --` 與反白 **`AUTH ERR`**（納入 PBM snapshot 測試）。

---

## 8. 測試策略

1. **Grid Template 測試 (`grid.rs`)**：驗證 4 列模板切分精確涵蓋 `250×128`（包含 `REMOTE_UPLOAD_GRID` 左右兩欄精確 `125/125`），以及透過 `#[should_panic]` 驗證非法（L 型、分裂、空列）模板被拒絕。
2. **Frame 與 DisplayLoop 測試 (`frame.rs`, `display_loop.rs`)**：驗證 `90°`/`270°` 旋轉與 polarity 打包、`to_pbm()` 輸出精確 `4096` bytes 並符合 P4 規格；以 mock `Display` 驗證 debounce、max-wait 防餓死、相同 frame 略過刷新與 `SIGTERM` 清白睡眠。
3. **純函式 MVU 單元測試**：
   - `offline_update`：服務狀態映射、`link == DOWN` 覆蓋殘留 ARP、TOML 統計（0 筆、全成功、最近 3 筆失敗排序、無效耗時）。
   - `remote_upload`：hello 觸發 probe 與 `reprobe_pending`、probe 2 次逾時離線、SN/`requestId` 不符拒絕、發送前落盤失敗中止 publish、`partialSuccess`/`duplicate job id` 判定、`Waiting` 遲到恢復、2 分鐘與 3 小時逾時。
4. **Protocol / SigV4 / Store / Runtime 整合測試**：
   - `sigv4.rs`：驗證 canonical URI `/mqtt`、canonical query 不含 session token、簽後附加 token。
   - `store.rs`：驗證原子寫檔、正規化去重鍵、`NotFound` 空啟動與檔案損毀 fail-closed（使用 `TempDir`）。
   - `runtime.rs`：搭配 fake `MqttTransport` 與 `#[tokio::test(start_paused = true)]` 驗證每包最多 8 filter 分批訂閱、重啟恢復未完成 hook 與逾時觸發。
5. **PBM Snapshot 測試**：覆蓋 `offline-update`（正常、多筆失敗、無報告）與 `remote-upload`（連線中、14 台混合狀態截斷、純監看無授權、憑證過期 `AUTH ERR`），於本機 x86_64 逐位元比對 `tests/fixtures/*.pbm`。

---

## 9. 建置與部署

### 9.1 交叉編譯設定 (`.cargo/config.toml`)

```toml
[target.aarch64-unknown-linux-gnu]
linker = "aarch64-linux-gnu-gcc"
```

### 9.2 `Makefile` 目標與 `local.mk` 介面

| Target | 行為 |
|---|---|
| `make build` | 本機 `cargo build` |
| `make test` | `cargo test`（全測試與 PBM snapshot 比對，無硬體、無真實網路） |
| `make lint` | `cargo fmt --check && cargo clippy --all-targets -- -D warnings` |
| `make run` | 依本機參數執行（開發驗證用） |
| `make deploy` | 讀入筆電端 untracked `local.mk` → `cargo build --release --target aarch64-unknown-linux-gnu` → 先執行 `systemctl stop epaper-status` 與 `systemctl reset-failed epaper-status`（避免 `ETXTBSY`、`Unit already exists` 與 SPI/GPIO `EBUSY`）→ `scp` binary 至 `.tmp` 並原子 `mv` 替換 → 透過 SSH stdin 搭配 `umask 077` 將 `local.mk` 內的敏感變數即時寫入遠端 `0600` 的 `epaper.env` → 以 `systemd-run --unit=epaper-status --property=EnvironmentFile=$(PI_DIR)/epaper.env --property=WorkingDirectory=$(PI_DIR)` 啟動 |

所有敏感資訊統一集中於筆電端的 untracked `local.mk`（不需另外維護 `.env`），需定義之變數：`PI_HOST`、`PI_USER`、`PI_DIR`（兼作 `WorkingDirectory`，例如 `/opt/epaper-status`）、`RUN_ARGS`（啟動參數，如 `--screen remote-upload --vehicle ...`），以及敏感環境變數（`AWS_IOT_ENDPOINT`、`AWS_REGION`、`MQTT_CLIENT_ID`、`AWS_ACCESS_KEY_ID`、`AWS_SECRET_ACCESS_KEY`、`AWS_SESSION_TOKEN` 等，由 `make deploy` 寫入遠端 `0600` `epaper.env`）。Pi 5 執行帳號須具 root 或 `spi`、`gpio` 群組與讀取 `/massdata/ota/`、system D-Bus 權限。

### 9.3 `.gitignore`

必含：`target/`、`local.mk`、`hooks.toml`、`roster.toml`、`.env`、`tests/fixtures/*.pbm.new`。
