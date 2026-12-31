# TailDesk — 透過 Tailscale 直連的輕量遠端桌面

類似 RustDesk / Chrome 遠端桌面，但**不需要任何中繼伺服器**：所有連線都走你自己的 Tailscale 網路（WireGuard 端對端加密）。

```
 ┌─────────────┐   Tailscale (WireGuard)   ┌──────────────────────────┐
 │ iPhone/iPad │ ────── ws:// ───────────▶ │ Windows 被控端            │
 │ TailDesk App│                           │ taildesk-host.exe (Rust) │
 └─────────────┘                           │  ├ DXGI 擷取（GDI 備援）  │
 ┌─────────────┐                           │  ├ H.264（NVENC 等硬體）  │
 │ Windows     │ ────── ws:// ───────────▶ │  │  或 Windows 軟體編碼   │
 │ Viewer(Rust)│                           │  └ SendInput 滑鼠/鍵盤    │
 └─────────────┘                           └──────────────────────────┘
```

| 元件 | 語言 | 大小 | 說明 |
|---|---|---|---|
| `crates/host` | Rust | ~1.9 MB | 被控端，單一 exe；可直接執行或 `--install` 成系統服務 |
| `crates/viewer` | Rust (egui) | ~7 MB | Windows 原生控制端 |
| `crates/proto` | Rust | – | 共用通訊協定 |
| `crates/update` | Rust | – | 共用的自動更新（檢查、下載、核對） |
| `crates/h264` | Rust | – | H.264 編碼與解碼（Windows Media Foundation；有顯示卡就用硬體編碼） |
| `web/` | JS | – | iOS App 的觸控客戶端（App 內建，Host 不再提供網頁版） |
| `ios/` | Swift | – | iOS App 外殼（全螢幕 WKWebView + 震動回饋），可用 SideStore 安裝 |

## 功能

- 只接受 Tailscale 網段（`100.64.0.0/10`、`fd7a:115c:a1e0::/48`）與本機連線，並需密碼
- 畫面一律用 H.264：有 NVIDIA / Intel / AMD 顯示卡就用硬體編碼，沒有或出錯就用 Windows 內建的軟體編碼。超過編碼器上限的「全部螢幕」（例如兩個 2K 螢幕並排 5120×1440）會先縮成一半再送
- v0.1.22 起不再使用 JPEG：控制端要 v0.1.21 以上（iPhone 要 iOS 16.4 以上），太舊的控制端會被拒絕並顯示原因
- 螢幕擷取用 DXGI Desktop Duplication：由顯示卡複製畫面，畫面沒變時 Windows 直接告知、不用整張比對；旋轉成直式的螢幕也支援。DXGI 不能用時（例如 RDP 工作階段）自動改用 GDI，之後每 10 秒再試
- 畫面靜止時幾乎不耗頻寬與 CPU；以 ack 做流量控制，網路慢時不會越來越延遲
- 可即時調整畫質、FPS
- 斷線自動重連；離開時自動放開所有按住的鍵（不會卡鍵）
- 中文輸入：手機端直接用 iOS 注音/拼音輸入，以 Unicode 送到電腦

### 觸控手勢（iOS）

| 手勢 | 動作 |
|---|---|
| 單指輕點 | 左鍵（連點兩下＝雙擊） |
| 單指**長按後放開** | 右鍵 |
| 單指**長按後移動** | 按住左鍵拖曳（選取文字、拖檔案、拖視窗） |
| 雙指輕點 | 右鍵 |
| 雙指【滾輪模式】張開 / 收合 | 滾輪往上 / 往下（雙指上下滑也能捲動） |
| 雙指【縮放模式】張開 / 收合 | 放大 / 縮小畫面，雙指拖曳移動畫面 |
| **右下角圓鈕** | **一鍵切換** 滾輪 ⇄ 縮放 |
| 三指輕點 | 開 / 關鍵盤 |

工具列：觸控板 ⇄ 直接點擊模式、鍵盤、特殊鍵面板（Ctrl/Alt/Shift/Win 可鎖定、方向鍵、F1–F12、複製貼上、Alt+Tab、工作管理員…）、適應畫面、設定（畫質、FPS、觸控板速度、滾動速度、自然捲動）。

## 使用方式

### 1. 被控電腦（Windows）

1. 安裝並登入 [Tailscale](https://tailscale.com/)（建議在 Tailscale 設定中開啟「Run unattended」，未登入 Windows 時也保持連線）
2. **建議：安裝成系統服務（完整權限）**

   ```powershell
   taildesk-host.exe --install
   ```

   會跳出 UAC，同意後自動完成：
   - 程式複製到 `C:\Program Files\TailDesk\`，建立開機自動啟動的 `TailDesk` 服務（LocalSystem）
   - 服務在目前登入的工作階段以 **SYSTEM 權限**啟動代理程式，並自動跟著切換桌面：
     **UAC 提示、鎖定畫面、登入畫面都能看、能點、能輸入密碼**；也能操作系統管理員權限的視窗
   - 開放 **Ctrl+Alt+Del**（設定 `SoftwareSASGeneration` 政策）
   - 新增防火牆規則（程式本身仍只接受 Tailscale 網段連線）
   - 沿用原本的密碼；設定檔改存在 `C:\ProgramData\TailDesk\host.json`，紀錄檔 `host.log`

   之後要改設定：`taildesk-host.exe --install --set-password 新密碼`（會自動重啟服務）。
   查看密碼與網址：`taildesk-host.exe --info`。移除：`taildesk-host.exe --uninstall`（服務、程式、密碼設定、紀錄檔、防火牆規則一次刪乾淨；重裝後會產生新密碼）。

3. 或者不安裝，直接執行 `taildesk-host.exe`（主控台模式，目前使用者權限），畫面會顯示連線位址與密碼：
   ```
   密碼：xxxxxxxxxx
   位址：          100.x.y.z:47300
   ```
3. 第一次執行時 Windows 防火牆會詢問，請允許（Tailscale 網路通常屬於「私人網路」）

常用參數：

```powershell
taildesk-host.exe --set-password 我的密碼   # 自訂密碼
taildesk-host.exe --new-password            # 重新產生隨機密碼
taildesk-host.exe --quality 60 --fps 30     # 預設畫質（預設 60）/ 每秒張數（預設 30）
taildesk-host.exe --port 47300
```

設定檔：`%APPDATA%\TailDesk\host.json`

> 主控台模式無法操作 UAC / 鎖定畫面 / 系統管理員視窗，也不能送 Ctrl+Alt+Del；這些請用 `--install` 服務模式。

### 2a. iPhone / iPad — App（SideStore）

1. SideStore →「Sources」→「＋」加入來源（永遠指向最新版）：
   ```
   https://github.com/LAZYMAOUSE/TailDesk/releases/latest/download/sidestore.json
   ```
   之後在來源裡就能安裝 / 更新 TailDesk。也可以直接從 [Releases](https://github.com/LAZYMAOUSE/TailDesk/releases) 下載 `TailDesk.ipa` 用 SideStore 開啟。
2. SideStore 會用你的 Apple ID 簽名（免費帳號 7 天需重新整理）
3. 手機開啟 Tailscale App 並連線
4. 打開 TailDesk →「＋ 新增主機」→ 位址填 `100.x.y.z` 或 MagicDNS 名稱、填密碼 → 點主機連線
5. 需要 iOS 16.4 以上（畫面用 H.264，靠 iOS 內建的 WebCodecs 解碼）

### 2b. Windows 控制 Windows

執行 `taildesk-viewer.exe` → 新增主機 → 連線。
- `Ctrl+Alt+Enter`：切換全螢幕（不會傳到遠端）
- 放大畫面：工具列「－ 倍率 ＋」、`Ctrl+Alt+滾輪`、`Ctrl+Alt+=` / `Ctrl+Alt+-`，`Ctrl+Alt+0` 回到剛好放進視窗（都不會傳到遠端）。放大後拖曳捲軸，或把滑鼠移到畫面邊緣來移動
- 工具列「視窗 1 2…」：每個遠端螢幕可以各開一個獨立視窗。亮著代表開著，點一下開啟或關閉；各視窗大小、位置互不影響，「中斷」會關閉全部
- 按住滑鼠可以直接從一個視窗拖到另一個視窗，遠端的程式視窗或檔案會跟著移到那個螢幕（兩個視窗都要看得到）
- 工具列的圖釘：釘住就一直顯示；取消釘選會自動隱藏，滑鼠停在畫面最上緣才顯示
- 工具列顯示 Ping、目前的接收速度和這次連線累計的流量；延遲偏高會變黃、變紅。主機的 host.log 也會在每次斷線時記下連線時間與傳送量
- 主機要 v0.1.21 以上（更舊的主機只會送 JPEG，Viewer 會請你先更新主機）
- 省流量：Viewer 最小化或 App 切到背景時，主機暫停傳送畫面（只留心跳），回來時立刻重送整張（主機要 v0.1.20 以上；舊版主機照常傳送）。「🔄」在連線卡住時會直接重新連線，10 秒沒有回應也會自動重連
- Ctrl+C / Ctrl+V 等快捷鍵會原樣傳到遠端
- 在本機複製文字或圖片後，切到 Viewer 就能在遠端直接 `Ctrl+V` 貼上（Host 與 Viewer 都要 v0.1.18 以上；目前只有本機 → 遠端）
- 工具列「輸入剪貼簿文字」：把文字直接打到遠端，給不能貼上的地方用（例如登入畫面）

## 自動更新（Windows）

- **Host（服務模式）**：開機 1 分鐘後及之後每 6 小時檢查 GitHub Release。下載並核對 SHA-256 後，等到沒有人連線才更換；新版無法正常啟動時會自動換回舊版。紀錄在 `host.log`（`[update]`）。
  關閉：`taildesk-host.exe --install --auto-update false`
- **Viewer**：開啟時在背景更新，下次開啟（或按「立即重新啟動」）生效。連線頁下方可按「立即檢查更新」，也可取消勾選「自動更新」。
- 主控台模式的 Host 只會提示有新版，不會自動更換。

更新的信任來源是這個 GitHub repo：能在這裡發布 Release 的人，就能在已安裝的電腦上執行程式，請保護好 GitHub 帳號（開啟兩步驟驗證）。

## 編譯

### Windows（Host + Viewer）

需要 Rust（`rustup`）。

```powershell
.\build.ps1          # release 版，輸出到 .\dist
.\build.ps1 test     # 單元測試
```

`build.ps1` 會自動偵測：有 Windows SDK 就用 MSVC，沒有就改用 GNU 工具鏈型別檢查。

### iOS App（不需要 Mac）

把專案推到 GitHub，`.github/workflows/build.yml` 會在 GitHub 的 macOS 機器上：

1. `xcodegen generate` 產生 Xcode 專案（定義在 `ios/project.yml`）
2. `xcodebuild` 以**不簽名**模式編譯
3. 打包成 `TailDesk.ipa`，到 Actions 頁面的 Artifacts 下載

推送 `v*` 標籤（例如 `v0.1.0`）時，會自動建立 GitHub Release 並附上 exe 與 ipa。

有 Mac 的話也可以本機編譯：

```sh
brew install xcodegen
cd ios && xcodegen generate && open TailDesk.xcodeproj
```

## 通訊協定

見 [crates/proto/src/lib.rs](crates/proto/src/lib.rs)。

- Client → Host：JSON（`auth`、`ack`、`move`、`button`、`wheel`、`key`、`text`、`config`、`visibility`…），按鍵使用 W3C `KeyboardEvent.code` 名稱
- Host → Client：JSON（`hello`、`auth_ok`、`size`…）＋ 二進位訊息：H.264 畫面（游標位置 + 寬高 + Annex B 資料，關鍵幀帶 SPS / PPS），畫面沒變時只送游標位置
- 客戶端要在 `auth` 的 `codecs` 寫 `["h264"]`，沒寫的會收到 `auth_fail`
- 主機收到不認得的訊息會忽略，所以新舊版本的主機、Viewer、App 可以互連

## 目前限制與後續方向

- 服務模式控制的是「實體主控台」工作階段；若有人用 RDP 登入，畫面會是主控台那一個
- 本機的 Win 鍵、Alt+Tab 在 Viewer 中會被本機系統先攔截（可用工具列按鈕代替）
- 尚無遠端 → 本機的剪貼簿、檔案傳輸、聲音
- 效能升級路線：DXGI 畫面目前會先複製到記憶體再轉色彩、送編碼器；之後可改成整段留在顯示卡上（顯示卡轉 NV12 → 硬體編碼器）
