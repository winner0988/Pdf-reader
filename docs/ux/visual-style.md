# 視覺風格指南（Visual Style Guide）

本文件定義 PDF Reader 的視覺語言規範（工作卡 UX-02 第 1 步，對應 Issue #393、ADR 0007 與 `docs/ux/screen-map.md`）。所有前端介面元件的顏色、圓角、陰影、圖示、字型與動態效果均遵循本規範。

---

## 1. 原則與不做什麼（Non-Goals & Rationale）

為維持完全離線（ADR 0009）、隱私優先、極致效能與最高無障礙標準，本產品堅持以下原則：

- **不在 app 內置放 GIF 或影片**：
  - *理由*：GIF 在 125%、150% 等 Windows 高 DPI 縮放下會模糊失真；無法隨深色模式適應切換；無法被 `prefers-reduced-motion` 規則控制（會持續循環播放造成認知負擔）；數秒的動態即佔用數 MB 資源。動態教學示範一律放置於外圍文件（README、使用手冊與 GitHub 發行頁）。
- **閱讀畫布與文件捲動不加動畫**：
  - *理由*：閱讀與效能絕對優先。數百頁的長文件需要即時、穩定的捲動與縮放回饋，任何裝飾性動畫都會造成延遲或干擾閱讀。
- **不更換 UI 框架**：
  - *理由*：依 ADR 0007，維持 React + Tailwind CSS + shadcn/ui，不引入額外第三方元件庫。
- **不更換圖示庫**：
  - *理由*：全域統一使用 Lucide React 圖示，維持視覺語彙一致，不隨意引入額外圖示套件。
- **不載入網路字型與打包字型**：
  - *理由*：遵守不連網原則（AGENTS.md 原則 1）與輕量化要求，介面嚴格僅使用作業系統內建字型（OS fonts only），杜絕連網隱私疑慮與字型授權風險。
- **不引入重量級動畫函式庫**：
  - *理由*：不使用 Framer Motion、Lottie 等第三方套件，所有過渡與微動態僅仰賴原生輕量 CSS transition 與 keyframe animation。
- **不變更版面配置、功能與介面文字**：
  - *理由*：本卡僅建立視覺樣式與配色規範，不更動既有 DOM 結構、互動行為與 i18n 文字（`src/i18n/zh-TW.ts`），確保 E2E 測試與無障礙名稱完全穩定相容。

---

## 2. 色彩系統（Color System）

配色採現代、溫潤且專業的設計，去除原先全灰冷調的死板感，並引入象徵信任、隱私與專業的**經典寶藍強調色（Brand Accent）**。

### 2.1 設計概念
1. **中性色（Neutral Warmth）**：
   - 帶極低彩度的微暖石/暖紙色調（OKLCH chroma 約 0.004～0.012，hue 75°）。
   - 避免純黑白與冷灰的生硬感，在長久閱讀時提供舒適且護眼的視覺基底。
2. **品牌強調色（Accent Color）**：
   - **淺色模式**：深寶藍 `oklch(0.46 0.15 255)`（約 `#0256a9`），沉穩內斂，文字對比達 7.02:1。
   - **深色模式**：天青藍 `oklch(0.70 0.14 255)`（約 `#5fa1f3`），明亮清晰，對比達 7.40:1。
   - **焦點框（`--ring`）**：淺色 `oklch(0.50 0.15 255)`（`#1462b7`）、深色 `oklch(0.65 0.14 255)`（`#4f91e2`）。
3. **強調色使用範圍**：
   - 主要動作按鈕（Primary Buttons，如「開啟檔案」、「開始」）。
   - 焦點框（Focus Ring，`--ring`，鍵盤導覽時的可視焦點）。
   - 選取狀態（Selection：網頁文字選取 `::selection`、畫布文字選取遮罩、縮圖多選背景）。
   - 目前使用中的分頁（Active Tab 頂部 2px 強調色指示線）。
   - 目前頁面的縮圖外框（Thumbnail Current Page Ring）。
   - 拖放檔案進入視窗時的虛線外框（Drop Target Dashed Outline）。
   - 縮圖拖曳排序時的放置指示線（Drop Indicator Line）。
   - 載入狀態的轉圈圖示（Loading Spinner）。

### 2.2 色彩 Token 與無障礙對比度表

所有色彩均通過 WCAG 2.1 Level AA 標準：
- **一般文字**：對比度 $\ge 4.5:1$。
- **次要文字（`--muted-foreground`）**：在淺色與深色背景下均特地維持 $\ge 5.0:1$（避免 shadcn 預設 4.3:1 的邊緣問題）。
- **非文字元件（焦點框、控制項外框）**：WCAG 1.4.11 對比度 $\ge 3.0:1$。

#### Token 定義與對照表

| Token | 用途說明 | 淺色模式 (Light) | 深色模式 (Dark) |
|---|---|---|---|
| `--background` | 主視窗與畫布基底背景 | `oklch(0.995 0.004 75)` (`#fffdfa`) | `oklch(0.145 0.008 75)` (`#0c0a07`) |
| `--foreground` | 主要內文與標題文字 | `oklch(0.145 0.008 75)` (`#0c0a07`) | `oklch(0.985 0.004 75)` (`#fcfaf7`) |
| `--card` / `--popover` | 卡片、面板、對話框與彈出選單底色 | `oklch(1.0 0.002 75)` (`#fffffe`) | `oklch(0.205 0.008 75)` (`#191713`) |
| `--card-foreground` / `--popover-foreground` | 卡片與彈出選單內的文字 | `oklch(0.145 0.008 75)` (`#0c0a07`) | `oklch(0.985 0.004 75)` (`#fcfaf7`) |
| `--primary` | 品牌強調色（主要按鈕底色、選取、縮圖框、拖放線） | `oklch(0.46 0.15 255)` (`#0256a9`) | `oklch(0.70 0.14 255)` (`#5fa1f3`) |
| `--primary-foreground` | 主要按鈕上的文字 | `oklch(0.985 0.004 75)` (`#fcfaf7`) | `oklch(0.145 0.008 75)` (`#0c0a07`) |
| `--secondary` | 次要按鈕與次要區塊底色 | `oklch(0.965 0.006 75)` (`#f6f3ef`) | `oklch(0.269 0.008 75)` (`#292622`) |
| `--secondary-foreground` | 次要按鈕與次要區塊文字 | `oklch(0.205 0.008 75)` (`#191713`) | `oklch(0.985 0.004 75)` (`#fcfaf7`) |
| `--muted` | 靜音/弱化底色（分頁列底色、側欄底色、停用區） | `oklch(0.965 0.006 75)` (`#f6f3ef`) | `oklch(0.269 0.008 75)` (`#292622`) |
| `--muted-foreground` | 次要輔助文字、提示、停用狀態文字 | `oklch(0.515 0.012 75)` (`#6c6760`) | `oklch(0.72 0.008 75)` (`#a8a49f`) |
| `--accent` | 列表項、選單項懸停底色 | `oklch(0.965 0.006 75)` (`#f6f3ef`) | `oklch(0.269 0.008 75)` (`#292622`) |
| `--accent-foreground` | 懸停時的文字顏色 | `oklch(0.205 0.008 75)` (`#191713`) | `oklch(0.985 0.004 75)` (`#fcfaf7`) |
| `--destructive` | 警示、危險、錯誤與刪除按鈕底色 | `oklch(0.577 0.245 27.325)` (`#e7000b`) | `oklch(0.704 0.191 22.216)` (`#ff6467`) |
| `--border` | 分隔線與控制項邊框 | `oklch(0.915 0.008 75)` (`#e6e2dd`) | `oklch(0.985 0.004 75 / 10%)` |
| `--input` | 輸入框邊框與背景底色 | `oklch(0.915 0.008 75)` (`#e6e2dd`) | `oklch(0.985 0.004 75 / 15%)` |
| `--ring` | 鍵盤導覽時的可視焦點環（Focus Ring） | `oklch(0.50 0.15 255)` (`#1462b7`) | `oklch(0.65 0.14 255)` (`#4f91e2`) |
| `--sidebar` | 側欄面板底色 | `oklch(0.985 0.005 75)` (`#fcfaf6`) | `oklch(0.205 0.008 75)` (`#191713`) |
| `--sidebar-foreground` | 側欄面板文字 | `oklch(0.145 0.008 75)` (`#0c0a07`) | `oklch(0.985 0.004 75)` (`#fcfaf7`) |
| `--sidebar-primary` | 側欄主要強調項目底色 | `oklch(0.46 0.15 255)` (`#0256a9`) | `oklch(0.70 0.14 255)` (`#5fa1f3`) |
| `--sidebar-ring` | 側欄元件之焦點環 | `oklch(0.50 0.15 255)` (`#1462b7`) | `oklch(0.65 0.14 255)` (`#4f91e2`) |

#### 對比度檢測數值表（WCAG Contrast Ratios）

| 組合情境 | 前景 Token | 背景 Token | 淺色對比度 | 深色對比度 | WCAG AA 標準 | 結論 |
|---|---|---|---|---|---|---|
| 主要按鈕文字 | `--primary-foreground` | `--primary` | **7.02:1** | **7.40:1** | $\ge 4.5:1$ | ✓ 通過 |
| 主畫面內文 | `--foreground` | `--background` | **19.51:1** | **18.96:1** | $\ge 4.5:1$ | ✓ 通過 |
| 卡片與對話框文字 | `--card-foreground` | `--card` | **19.77:1** | **17.16:1** | $\ge 4.5:1$ | ✓ 通過 |
| 弱化次要文字（在弱化底色上） | `--muted-foreground` | `--muted` | **5.09:1** | **6.09:1** | $\ge 5.0:1$ | ✓ 通過 |
| 弱化次要文字（在主背景上） | `--muted-foreground` | `--background` | **5.55:1** | **7.98:1** | $\ge 4.5:1$ | ✓ 通過 |
| 次要按鈕文字 | `--secondary-foreground` | `--secondary` | **16.18:1** | **14.48:1** | $\ge 4.5:1$ | ✓ 通過 |
| 選單項目文字 | `--accent-foreground` | `--accent` | **16.18:1** | **14.48:1** | $\ge 4.5:1$ | ✓ 通過 |
| 焦點框（Focus Ring） | `--ring` | `--background` | **5.99:1** | **6.10:1** | $\ge 3.0:1$ (非文字) | ✓ 通過 |
| 強調色邊框（主背景上） | `--primary` | `--background` | **7.22:1** | **7.40:1** | $\ge 3.0:1$ (非文字) | ✓ 通過 |
| 強調色邊框（弱化底色/分頁列上） | `--primary` | `--muted` | **6.62:1** | **5.65:1** | $\ge 3.0:1$ (非文字) | ✓ 通過 |
| 破壞/危險性文字 | `--destructive` | `--background` | **4.70:1** | **6.85:1** | $\ge 4.5:1$ | ✓ 通過 |
| 側欄文字 | `--sidebar-foreground` | `--sidebar` | **18.89:1** | **17.16:1** | $\ge 4.5:1$ | ✓ 通過 |

---

## 3. 圓角規格（Border Radius）

元件圓角依語義層級與尺寸依序遞增，基準值 `--radius: 0.625rem` (10px)：

- **微小元件 (`rounded-sm`, 4px / `calc(var(--radius) * 0.4)`)**：
  - 縮圖卡片（Thumbnail sheet）、鍵盤按鍵標籤（`<kbd>`）、勾選框。
- **標準互動元件 (`rounded-md`, 6px / `calc(var(--radius) * 0.6)`)**：
  - 分頁標籤頂部（`rounded-t-md`）、分頁選單項（Tab triggers）、提示訊息方塊、縮圖外層包裝。
- **控制項與按鈕 (`rounded-lg`, 8px / `calc(var(--radius) * 0.8)`)**：
  - 按鈕（Buttons）、輸入框（Inputs）、工具列容器、下拉選單容器、右鍵功能表容器。
- **浮動對話框 (`rounded-xl`, 14px / `calc(var(--radius) * 1.4)`)**：
  - 所有模態對話框（Dialog popovers，如「設定」、「關於」、「批次處理」等）。
- **圓形指示器 (`rounded-full`)**：
  - 縮圖插入拖曳指示球、狀態圓點、部分圖示膠囊背景。

---

## 4. 陰影規格（Shadows & Elevation）

遵循現代 Windows 桌面原生設計語言，採扁平輕量化陰影，輔以微透邊框（`ring-1 ring-foreground/10`）界定層次：

- **層級 0（Flat / None）**：
  - 工具列、狀態列、閱讀器畫布。
- **層級 1（Subtle / `shadow-xs`, `shadow-sm`）**：
  - 外框按鈕（Outline buttons）、一般浮起卡片、縮圖頁面陰影。
- **層級 2（Popovers & Menus / `shadow-md`）**：
  - 下拉選單（DropdownMenu）、右鍵功能表（ContextMenu）、工具提示（Tooltip）。
- **層級 3（Modal Dialogs / `shadow-lg`）**：
  - 模態對話框（Dialog）、遮罩上方浮動面板。搭配深色模式下的 `ring-1 ring-foreground/10`，在暗黑背景下依然有清晰邊界。

---

## 5. 圖示規格（Icons）

- **圖示庫**：統一採用 `lucide-react`。
- **筆畫風格**：保持 Lucide 預設 stroke width (2px)，向量形狀在 100%、125%、150% 縮放下均保持清晰銳利。
- **尺寸等級**：
  - `size-3.5` (14px)：分頁狀態小圖示（載入、鎖定、警告）。
  - `size-4` (16px)：按鈕內前綴圖示、選單項目圖示、狀態列輔助圖示。
  - `size-5` (20px)：主工具列按鈕圖示（翻頁、縮放、旋轉、搜尋、更多）。
  - `size-16` (64px)：一般空狀態中心引導圖示。
  - `size-24` (96px)：開始畫面中心向量插畫。
- **無障礙規範**：
  - 純裝飾用圖示一律標記 `aria-hidden`。
  - 獨立圖示按鈕必須具備 `aria-label` 或工具提示，不得僅依賴視覺圖示表達功能。

---

## 6. 字型規格（Typography）

- **字型家族（Font Family）**：
  嚴格僅使用作業系統內建系統字型，不打包 WebFont 檔案，不發出網路字型請求：
  ```css
  --font-sans: system-ui, "Segoe UI", "Microsoft JhengHei UI", "Microsoft JhengHei", "PingFang TC", "Noto Sans CJK TC", sans-serif;
  ```
  在繁體中文 Windows 系統下優先匹配微軟正黑體 UI（Microsoft JhengHei UI），確保繁體中文筆畫端正易讀。
- **排版層級**：
  - 視窗主標題 / 空狀態標題：`text-2xl font-semibold`
  - 對話框標題 / 區塊主標題：`text-lg font-semibold`
  - 一般內文 / 按鈕文字 / 分頁名稱：`text-sm font-medium`
  - 狀態列 / 側欄輔助資訊 / 快捷鍵提示：`text-xs`
  - 鍵盤按鍵標記：`text-[10px]`

---

## 7. 動態與轉場規則（Motion & Transitions）

- **減少動態模式（`prefers-reduced-motion`）**：
  當使用者在 Windows 系統設定中關閉「動畫效果」時，`src/index.css` 的全域規則會強制將動畫與過渡持續時間壓至 `0.01ms`，動畫重複次數限制為 1，完全停用所有動態效果與微光循環。所有元件、虛擬元素（`::before`、`::after`）均受此規則保護。
- **微動態基本規範**：
  - 時間維持在 **150ms 至 250ms** 之間。唯一例外是骨架載入的微光循環（2 秒），它是循環動畫而非一次性過渡，且在減少動態模式下會停止（見 §7.1）。
  - 動畫屬性僅允許 `transform`、`translate`、`scale` 與 `opacity`，確保由 GPU 加速合成，絕不觸發 DOM 排版重繪（reflow）。
  - 不使用任何外部動畫套件，純依賴原生 CSS transition 與 keyframes。
  - 動態進行中不得遮擋點擊互動（維持可點擊性），亦不得變更焦點順序。
  - 閱讀區的畫布頁面與文件捲動不加動畫（效能與閱讀優先）。
- **開始畫面與拖放動態（Start Screen & Drop Motion，UX-02 第 2 步定案）**：
  - **插畫構成**：自訂手繪純幾何向量 SVG（`StartIllustration`，`viewBox="0 0 96 96"`），以紙張頁面（含折角與內容預覽線）搭配隱私盾牌與鎖頭，具體表達「離線、注重隱私的閱讀器」。不載入任何外部資源或點陣圖，純向量路徑在 100%、125%、150% 等任何高 DPI 縮放下均保持清晰銳利。圖示標記 `aria-hidden="true"`，不干擾無障礙輔助科技。
  - **色彩來源**：所有色彩嚴格僅取自 `currentColor` 與現有 CSS Token，不寫死任何色碼：
    - 文件外框與內文預覽線：`currentColor`（繼承 `--muted-foreground`，線條透明度 0.3）。
    - 文件底色：`--card`。
    - 折角微光：`--primary`（透明度 0.12）。
    - 盾牌底色：`--background`。
    - 盾牌輪廓與鎖頭本體：品牌強調色 `--primary`（淺色為深寶藍、深色為天青藍，均符合 WCAG AA 對比度）。
    - 鎖孔：`--primary-foreground`。
  - **拖放動態**：當檔案拖曳進入視窗時（`data-drop-indicator`），邊框呈現品牌強調色虛線框（`border-2 border-dashed border-primary`），動態持續時間為 **200ms**（`ease-out`），只動 **`scale`**（0.98 → 1）與 **`opacity`**（0 → 1）（`scale` 是 CSS 的獨立屬性，跟 `transform` 一樣由 GPU 合成，不觸發 reflow）。在系統開啟「減少動態」模式下，全域 `prefers-reduced-motion` 規則會將其過渡時間壓至 0.01ms 即時呈現。

### 7.1 定案微動態規格表（UX-02 第 3 步定案）

| 互動情境 | 適用位置 / 元件 | 時間 (Duration) | Easing | 動態屬性 (Properties) | 視覺效果說明 |
|---|---|---|---|---|---|
| **側欄開合** | `src/features/shell/Sidebar.tsx` | 200ms | `ease-out` (`cubic-bezier(0, 0, 0.2, 1)`) | `transform`, `opacity` | 展開時由左側微移入（`translateX(-8px)` → `0`）並淡入，不變更寬度或觸發重排版；關閉時立即移除無殘留。 |
| **切換分頁** | `src/features/tabs/TabBar.tsx`、`src/App.tsx` (`TabPane`)、`src/components/ui/tabs.tsx` | 200ms | `ease-out` | `opacity`, `colors` | 分頁按鈕狀態過渡，分頁內容於切換時 200ms 平滑淡入（`opacity: 0` → `1`），保持無障礙焦點區域穩定。 |
| **按鈕按下回饋** | `src/components/ui/button.tsx`、`IconButton` | 150ms | `ease-out` (`cubic-bezier(0, 0, 0.2, 1)`) | `translate`, `scale` | 按下時微縮放至 98%（`scale: 0.98`）並微下沉 1px（`translate: 0 1px`），放開時 150ms 平滑回彈，提供清晰觸覺回饋。Tailwind 4 把這兩個屬性獨立設定，所以過渡清單要列出 `translate` 與 `scale`。 |
| **存檔完成打勾** | `src/features/shell/StatusBar.tsx` | 200ms | `ease-out` (`cubic-bezier(0, 0, 0.2, 1)`) | `transform`, `opacity` | 只有存檔完成（一般存檔，或遮蔽後重讀驗證通過）的提示才出現前方打勾圖示（`<Check aria-hidden />`），以 200ms 彈性縮放（`scale(0.75)` → `1`）與淡入顯現。警告（遮蔽未通過、增量存檔仍留有刪除內容）不打勾。由存檔結果決定，不比對提示文字。 |
| **骨架載入微光** | `src/features/shell/states.tsx` (`LoadingState`)、`src/components/ui/skeleton.tsx` | 淡入 200ms / 微光 2s 循環 | `ease-out` / `ease`（未指定，瀏覽器預設） | `translate`, `opacity` | 開檔超過 300ms 進入載入狀態時，畫布顯示頁面骨架紙張，表面以微光（Shimmer，`translate` 由 -100% 走到 100%）沿 X 軸掠過，減少動態時完全靜止。 |

---

## 8. App 圖示（App Icon）

app 自己的圖示（exe、安裝檔、捷徑、工作列）。工作卡 UX-03（#547）。檔案總管裡的 PDF 檔用另一張紙形的圖示，見下面的 8.1。

- **圖形**：一張折角的紙、右下的盾牌，兩者之間一條防護線（盾牌的屋頂與左側）。以負責人 2026-11-13 提供的圖為出發點：那張圖是負責人用 AI 圖像工具產生的點陣圖，沒有放進 repo；這裡的 SVG 是照它的構圖手寫重畫的，配色改用本指南的顏色。
- **兩種配色**，原始檔都在 `src-tauri/icons/`：

| 配色 | 原始檔 | 底板 | 紙與盾牌 | 防護線 | 用在 |
|---|---|---|---|---|---|
| 藍底 | `app-icon.svg`、`app-icon-small.svg` | 寶藍漸層 `#0b65bf` → `#014a93`（上到下，以 `--primary` `#0256a9` 為中心） | `#fffdfa`（`--background`） | `#8ec2ff` | exe、安裝檔、捷徑等所有固定的圖示 |
| 深色底 | `app-icon-dark.svg`、`app-icon-dark-small.svg` | `#191713`（深色模式的 `--card`），內緣一圈 12% 的 `#fcfaf7` | `#fcfaf7` | 屋頂 `#5fa1f3`（深色模式的 `--primary`）、左側 `#1f74cf` | Windows 是淺色時的視窗與通知區域圖示（UX-04，#548） |

- **固定的圖示只有一張**：Windows 不會依深淺色替未封裝（非 MSIX）的 app 換 exe、捷徑與安裝檔的圖示，所以這些地方一律用藍底，它在淺色與深色背景上都看得清楚。
- **執行中的圖示跟著 Windows 的模式**（UX-04，#548，`src-tauri/src/app_icon.rs`）：視窗圖示（標題列、執行中的工作列按鈕、`Alt+Tab`）與批次處理的通知區域圖示，Windows 是深色時用藍底，是淺色時用深色底，各是在那種工作列上比較醒目的一張。
  - 跟的是「Windows 模式」（設定 → 個人化 → 色彩 →「選擇預設 Windows 模式」，登錄值 `SystemUsesLightTheme`），也就是工作列的顏色；不是「app 模式」，那是頁面自己跟的。Windows 沒有這個值時當成深色。
  - app 開著的時候改模式，圖示跟著換，不必重開：一條執行緒等那個登錄機碼變動。只讀不寫，也不讀任何檔案：兩張圖示都是 exe 裡的資源（深色底是 `icon-dark.ico`，由 `build.rs` 放進去，編號在 app 圖示之後，所以檔案總管看到的仍然是藍底）。
  - 通知區域的圖示以 Windows 的小圖示尺寸（視窗圖示的一半，100% 縮放時是 16 px）取圖，用的是簡化版，不是把大圖縮小。
  - 釘選在工作列的 app **沒有在執行時**顯示的是捷徑的圖示，永遠是藍底。
- **簡化版**（`*-small.svg`）：32 px 以下防護線會糊成一團，所以拿掉防護線、把紙與盾牌之間的縫隙留寬、圖形放大到幾乎填滿底板。`icon.ico` 的 16、24、32 px 與 `32x32.png` 用簡化版，48 px 以上用完整版。
- **對比度**（WCAG 1.4.11，非文字 ≥ 3:1）：

| 組合 | 對比度 |
|---|---|
| 藍底：紙與盾牌 `#fffdfa` 對底板 | 5.70:1（上緣）～ 8.61:1（下緣） |
| 藍底：防護線 `#8ec2ff` 對底板 | 3.12:1（上緣）～ 4.71:1（下緣） |
| 深色底：紙與盾牌 `#fcfaf7` 對底板 | 17.18:1 |
| 深色底：防護線 `#5fa1f3`／`#1f74cf` 對底板 | 6.72:1／3.80:1 |

  藍底的底板本身在深色背景（`#191713`）上只有 2.05:1～3.09:1，辨識靠的是底板上的白色圖形。
- **重新產生圖檔**：改了 SVG 之後執行 `node scripts/release/app-icons.mjs`，它用 Tauri CLI 從兩個藍底的 SVG 畫出 `icon.ico`、`icon.icns` 與各個 PNG，從兩個深色底的 SVG 畫出 `icon-dark.ico`，從 PDF 檔圖示的 SVG 畫出 `pdf-file.ico`（8.1），不要手動編輯這些檔案。除了 `icon.icns`（只有 macOS 用，Tauri CLI 每次寫出的位元組不同），重新執行會得到相同的檔案。

### 8.1 PDF 檔的圖示（PDF File Icon）

檔案總管裡，用本 app 開啟的 PDF 檔顯示的圖示。工作卡 UX-06（#730）。

- **為什麼不用 app 圖示**：檔案總管裡的檔案幾乎都是直式的紙加上右上折角，方塊是程式與捷徑在用的。app 圖示放在檔案上是一整塊實心的藍色方塊，看起來像捷徑，也比旁邊的檔案重很多。所以 PDF 檔另用一張紙形的圖示，藍色只用在標籤與盾牌上。
- **圖形**：白紙、中灰色細邊、右上折角；一條藍色標籤從紙的左下方伸出紙外，裡面是白色的「PDF」；紙的上半部是縮小的 app 盾牌。字母畫成路徑或整數像素，不依賴字型，在哪台電腦上畫出來都一樣。
  - **先說類型，再說品牌**：Windows 預設隱藏副檔名，圖示是分辨檔案類型的主要線索，所以「PDF」是主角。盾牌只是 app 的記號，所以縮小：盾牌一大，容易被看成「這個檔案有加密或受保護」。
  - **標籤的位置**：Windows 11 上 Word、Excel 的文件圖示，也是把 app 的標誌放在紙的左邊、伸出紙外。這裡放的是寫著字的長條標籤，不是方塊：藍色方塊放在左下角，小尺寸時看起來就像 Word 的文件。
  - **伸出紙外**：多出來的寬度，讓「PDF」在 16 px 也寫得下。
  - **設計來源**：負責人 2026-11-25 先提供兩個方案 A、B（AI 生圖用的文字描述），比較之後選了 Claude 提出的方案 C。SVG 是手寫的，沒有使用 AI 產生的點陣圖。
- **配色**：

| 部位 | 顏色 |
|---|---|
| 紙 | `#fffdfa`（`--background`） |
| 邊線 | `#8f8a82`（中灰色，只用在這裡） |
| 折角 | `#e6e2dd`（`--border`） |
| 標籤 | `#0b65bf`（app 圖示底板漸層的上緣色，比 `--primary` 亮一點，理由見下面的對比度） |
| 盾牌 | `#0256a9`（`--primary`） |
| 「PDF」 | `#fcfaf7`（`--primary-foreground`） |

- **只有一張**：和 exe 的圖示一樣，Windows 不會依深淺色替未封裝的 app 換檔案圖示。白紙在淺色與深色的檔案總管裡都看得清楚。
- **每個尺寸各畫一張**（原始檔都在 `src-tauri/icons/`）：
  - 48 px 以上用 `pdf-file.svg`。直線的邊緣落在 48 px 的像素格上：邊線 1 px，「PDF」高 10 px、筆畫 2 px。
  - 32 px 以下每個尺寸有自己的原始檔，直接畫在那個尺寸的像素格上，一個單位就是一個像素。字母由整數像素組成，所以不會糊：

| 尺寸 | 原始檔 | 「PDF」的字母 | 盾牌 |
|---|---|---|---|
| 32 px | `pdf-file-32.svg` | 5 × 7 px，筆畫 2 px | 有 |
| 24 px | `pdf-file-24.svg` | 4 × 6 px，筆畫 1 px | 有 |
| 20 px | `pdf-file-20.svg` | 4 × 6 px，筆畫 1 px | 有 |
| 16 px | `pdf-file-16.svg` | 3 × 5 px，筆畫 1 px | 沒有，放不下 |

  - 20 px 是顯示比例 125% 時「詳細資料」與「清單」用的小圖示。少了這一張，Windows 得從別的尺寸縮放，字會糊掉。app 圖示上沒有字，所以不需要這個尺寸。
- **怎麼用上**：
  - `build.rs` 把 `pdf-file.ico` 放進 exe，當作編號 32514 的圖示資源。它排在 app 圖示之後，所以 exe 本身仍然顯示藍底。
  - 安裝程式把 `PdfReader.Document` 的 `DefaultIcon` 寫成 `pdf-reader.exe,-32514`，負數代表資源編號（`src-tauri/windows/installer-hooks.nsh`）。
  - Windows「預設應用程式」頁面上的圖示，以及圖片等檔案的右鍵選單「用 PDF Reader 建立 PDF」的圖示，代表的是 app，所以仍然用 app 圖示。
- **對比度**（WCAG 1.4.11，非文字 ≥ 3:1；文字 ≥ 4.5:1）。檔案總管的底色，淺色是 `#ffffff`，深色是 `#191919`：

| 組合 | 對比度 |
|---|---|
| 邊線 `#8f8a82` 對淺色底 | 3.43:1 |
| 邊線 `#8f8a82` 對深色底 | 5.13:1 |
| 紙 `#fffdfa` 對深色底 | 17.32:1 |
| 標籤 `#0b65bf` 對紙與淺色底 | 5.70:1～5.79:1 |
| 標籤 `#0b65bf` 對深色底 | 3.04:1 |
| 盾牌 `#0256a9` 對紙 | 7.12:1 |
| 「PDF」`#fcfaf7` 對標籤 | 5.56:1 |

  - `--border` 的 `#e6e2dd` 對白底只有 1.27:1，拿來當邊線的話，紙的輪廓在淺色的檔案總管裡會消失，所以邊線另用中灰色。折角的填色是 `#e6e2dd`，輪廓靠邊線畫出來。
  - 標籤伸出紙外的部分直接貼著檔案總管的底色。用 `--primary` 的 `#0256a9` 的話，對深色底只有 2.43:1，所以標籤改用亮一點的 `#0b65bf`。
- **重新產生**：執行 `node scripts/release/app-icons.mjs`。它用 Tauri CLI 從 `pdf-file.svg` 畫出 48 px 以上，從每個 `pdf-file-<尺寸>.svg` 只畫那一個尺寸的 PNG，合成 `pdf-file.ico`（16、20、24、32、48、64、256 px）。

## 9. 安裝檔的圖（Installer Images）

安裝精靈（NSIS）用到的圖示與圖片。工作卡 UX-05（#559）。設定在 `tauri.conf.json` 的 `bundle.windows.nsis`。

| 設定 | 檔案 | 出現在 |
|---|---|---|
| `installerIcon`、`uninstallerIcon` | `icons/icon.ico`（app 圖示，藍底，第 8 節） | 安裝檔與解除安裝程式在檔案總管裡的圖示、精靈的標題列 |
| `sidebarImage` | `windows/installer-sidebar.bmp`（原始檔 `installer-sidebar.svg`） | 歡迎頁與完成頁的左側 |
| `headerImage` | `windows/installer-header.bmp`（原始檔 `installer-header.svg`） | 其他頁（選資料夾、安裝中）與解除安裝程式各頁的頁首 |

- **側邊圖**：寶藍漸層（與 app 圖示的底板相同，`#0b65bf` → `#014a93`，上到下），上方三分之一是 app 圖示的圖形（紙、盾牌、防護線），右下角一個放大、7% 不透明的同一個圖形，只是裝飾。
- **頁首圖**：白底（與頁首相同），右端是完整的 app 圖示，緊鄰頁面標題。
- **圖裡沒有文字**：標題與說明是精靈自己的文字，跟著安裝語言（繁中、英文）變；同一組圖兩種語言共用。
- **只有一套配色**：NSIS 精靈不跟 Windows 的深色模式，一律是淺色，所以不像第 8 節的執行中圖示那樣分深淺色。
- **對比度**（WCAG 1.4.11）：側邊圖上的紙與盾牌 `#fffdfa` 對底 5.70:1～8.61:1、防護線 `#8ec2ff` 3.12:1～4.71:1（與 app 圖示相同）；頁首的圖示底板對白底 5.79:1～8.74:1。

### 9.1 尺寸

圖在頁面上的大小以對話框單位（dialog unit）固定，換成像素的比例跟著精靈的字型與顯示縮放變（側邊圖 109 × 193、頁首圖 100 × 35 單位；繁中的字型是新細明體 9 pt，英文是 MS Shell Dlg 8 pt）。2026-11-14 以 GDI 的字型量測算出、並在 200% 縮放的實機精靈上量過兩種語言都相符：

| 縮放 | 側邊圖（繁中） | 側邊圖（英文） | 頁首圖（繁中） | 頁首圖（英文） |
|---|---|---|---|---|
| 100% | 164 × 290 | 164 × 314 | 150 × 53 | 150 × 57 |
| 125% | 218 × 362 | 218 × 386 | 200 × 66 | 200 × 70 |
| 150% | 245 × 434 | 245 × 483 | 225 × 79 | 225 × 88 |
| 175% | 300 × 507 | 300 × 579 | 275 × 92 | 275 × 105 |
| 200% | 354 × 579 | 327 × 603 | 325 × 105 | 300 × 109 |

- 長寬比在這些情況之間差到 20%，NSIS 一律把圖拉到該處的大小（MUI2 的 `FitControl`；Tauri 的範本沒有提供其他方式的設定），所以不論圖做成什麼比例都會在某些情況被拉長或壓扁。SVG 用**繁中 100%** 的大小（164 × 290、150 × 53），它在範圍的中間：任何情況拉伸都不超過約 10%，圖形仍認得出來。
- NSIS 用 user32 的 `LoadImage` 拉伸，取最近的像素、不做平滑。所以 BMP 畫成 SVG 的**兩倍**（328 × 580、300 × 106），每個像素再取它與左、上、左上共 2 × 2 個像素的平均：剛好縮成一半時（繁中 100%），`LoadImage` 留下的是奇數列、奇數行的像素，正好是每個 2 × 2 區塊的平均，等於以原大小畫出、邊緣平滑；其他大小邊緣也不會出現鋸齒。
- 預覽：[精靈頁面（200% 縮放，繁中與英文）](screenshots/ux-05/wizard-pages.png)、[每種縮放與語言下 `LoadImage` 拉出的圖](screenshots/ux-05/stretched-sizes.png)（後者是用與 NSIS 相同的呼叫拉伸 BMP 的結果，不是整頁截圖）。

### 9.2 重新產生圖檔

改了 SVG 之後執行 `node scripts/release/installer-images.mjs`（需要先 `pnpm install`），不要手動編輯 BMP。它用 Tauri CLI 把 SVG 畫成兩倍大的 PNG，裁成 SVG 的大小、鋪在白底上、做上面的 2 × 2 平均，寫成 24 位元 BMP（NSIS 只讀 BMP）；不需要其他工具或依賴，重新執行會得到相同的檔案。改了 SVG 的大小要一併改 `scripts/release/installer-images.test.mjs` 裡的尺寸與上面的表。
