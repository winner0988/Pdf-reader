# 編輯頁面上原有的文字（B7-13）

**做法決定**：[ADR 0036](../adr/0036-edit-existing-text.md)（一次改一行，以 fork 的內容過濾移除舊字，新字用原字型、本機同款字型或最接近的本機字型並標示「已替代」）、[ADR 0018](../adr/0018-text-boxes-and-fonts.md)（字型只以位元組交給 worker，畫面拿不到路徑）、[ADR 0013](../adr/0013-editing-and-saving.md)（型別化編輯、復原與存檔）。

「編輯文字」工具讓使用者點頁面上的一行字，就地改成別的字：頁面上的舊字形真的被拿掉，新字從這一行原來的起點、沿原來的方向畫上去，保留字級、顏色、不透明度、旋轉、傾斜與水平縮放。一次改一行，不重排段落，只做橫書。掃描頁（B7-14，#751）與只改隱形文字層的「修正辨識的文字」（B7-12，[correct-recognised-text.md](correct-recognised-text.md)）是另外的功能。

## 資料流

```
畫面（PageEditableLines）
  │ get_editable_lines(doc, pageIndex)            ← 開著工具時，每頁列一次
  │ prepare_text_line({doc, page, line, expected, text, font})
  │ apply_edit(doc, { kind: "editTextLine", page, line, expected, text, model })
  ▼
主行程（commands.rs、documents.rs、text_lines.rs）
  │ 檢查權限（modify）、驗證參數；需要時讀已安裝字型的位元組
  ▼
pdf_worker（engine/edit_text.rs）
    GetEditableLines / CheckEditableLine / PrepareTextBox / Edit::EditTextLine
```

### 1. 列出一頁的行（`GetEditableLines`）

- **來源**：MuPDF 的結構化文字（只讀頁面內容，不讀註解）給出行；一行在字型、字級、顏色、填色方式或基線改變的地方切開，字距超過 1.5 個字級（`LINE_GAP_EM`，表格的下一格、下一欄）也切開。每一段就是一個可編輯的行，用一種字型、字級與顏色。
- **對字形**：每個字元再對到頁面內容裡畫它的字形。對法是走一次 fork 的 `PdfPage::filter_text`，選項 `no_update: true`、`instance_forms: false`、`recurse: false`，只走頁面自己的內容、什麼都不改，也不複製 Form。結構化文字分不出 `0`／`2`／`4 Tr`：同一個字畫兩次會併成一個字元，先填色再描邊也只看到填色。所以每個字形實際的 `Tr` 與不透明度要靠過濾走訪來讀。字元要對上字形，必須全部符合下面幾項：
  - 第一個字元相同；
  - 起點相差不到 0.15 個字級（`MATCH_EM`）；
  - 字級相差不到 2 %（`SIZE_TOLERANCE`）；
  - 方向夾角餘弦大於 0.999（`SAME_WAY`）；
  - 字形四邊形的中心落在這一行上下各內縮 15 % 的帶子裡（`INSET`，POC #725：行距小的相鄰兩行，外框會互相重疊）。

  字形依字元建索引並依 x 排序（`PageGlyphs::near`），不必拿每一行去比對整頁的字形。
- **假粗體**：同一行字在旁邊再畫一次來加粗時，會列成文字、字型、字級（±1 %）、顏色、方向都相同、起點相距不到 0.15 個字級的幾行。`without_copies` 把它們併成一行並記下每一次的起點。編輯時每一份都拿掉，新字在每個起點各畫一次，最多 8 份（`MAX_DRAWINGS`）。
- **每一行附上**：
  - 文字、矩形與四邊形；
  - 字級、顏色；
  - 字型特徵：名稱（不含子集標記）、粗體、斜體、襯線、等寬；
  - `room`：從起點沿這一行往前，到同一基線上的下一段字或頁緣的距離。
- **不能改的行**：列出來並附原因（`EditableLineRefusal`），頁面不變。
  - `type3Font`：Type 3 字型。
  - `unknownCharacters`：讀不出的字元（`U+FFFD` 或沒有 Unicode 的 CID／GID）；自訂編碼又沒有 `ToUnicode` 時就是這樣。Type 0 字型沒有 `ToUnicode` 串流、字集也不是 Adobe 的 CNS1／GB1／Japan1／Korea1 時，MuPDF 只能從字型本身（未嵌入時是替代字型）的 cmap 猜字，例如 `<0041>` 讀成 `^`，所以也列為讀不出（`guesses_characters`，和 MuPDF 的 `pdf_load_to_unicode` 同一條規則）。頁面上有這種字型時，字型名稱對不到頁面上任何字型物件的行也不能改：那是 MuPDF 換上的內建或後備字型畫的（名稱是那個字型自己的），分不出是不是代替猜字的字型；頁面上沒有猜字的字型時，這種行照常可以改。
  - `vertical`：直書。
  - `renderMode`：不是 `0 Tr` 的字，也就是描邊、隱形、裁切。
  - `unplaceable`：矩陣退化（行列式小於 `1e-6` 或含非有限值），或同一個字畫了超過 8 次。
- **整頁不能改**（`EditableLinesUnusable`）：
  - `signed`：文件有數位簽章；
  - `notAllowed`：作者以 `/P` 禁止修改（ADR 0013 的權限）。
- **上限**：
  - 座標與數量送出前先用 `ipc_contract` 的上限檢查：每頁最多 `MAX_EDITABLE_LINES_PER_PAGE = 20000` 行，每行最多 `MAX_EDITABLE_LINE_BYTES = 4096` 位元組，座標不超過 `MAX_PAGE_SIDE_PT`。
  - 頁外的字形（例如 x = 2,000,000）直接略過，所以主行程不會因為合約檢查失敗而關掉 worker。
  - 一頁最多讀 50 萬個字形（`MAX_PAGE_GLYPHS`）。
- **只列不改**：列行不會改動文件。測試把只列行之後的存檔，和完全沒動過的存檔逐位元組比較，結果相同。測試的頁面有 Type 3 字型，因為 `pdf_filter_type3` 不論 `no_update` 都會寫 `/Resources`；頁面也有兩頁共用的 Form。

### 2. 準備新字（`prepare_text_line`）

主行程先請 worker 檢查這一行（`CheckEditableLine`）：再列一次、比對 `expected`，並判斷原字型能不能直接寫新字（`own_font_text`）。原字型可以用的情況：

- **Type 0／`Identity-H`**：下層是 TrueType CID 字型且有嵌入，有 `ToUnicode`，並且 `ToUnicode` 能反查出每一個新字元。字形要有外框，CID 依 `CIDToGIDMap` 對到字形。
- **未嵌入的簡單字型**：Type1、TrueType 或 MMType1，使用 `WinAnsiEncoding`、沒有 `/Differences`、不是 symbolic，新字都在 Windows-1252 裡；有 `ToUnicode` 時，寫出的每個碼都要和它說的一致。
- 需要複雜排版的文字（`needs_layout`）一律不用原字型。

字型依下面的順序決定（ADR 0036）：

1. **原字型**：使用者沒選字型，且原字型可以用 → 不準備子集，`model: null`，寬度來自 worker 的量測。
2. **本機同款字型**：`text_lines.rs` 依名稱比對已安裝字型：
   - 先取家族鍵：去掉子集標記，取第一個 `-` 或 `,` 之前的部分，去掉 `PSMT`／`MT`／`PS` 結尾，轉小寫，去掉空白與連字號。
   - 再套別名：Helvetica → Arial、Times → Times New Roman、Courier → Courier New、標楷體／DFKai-SB、微軟正黑體等。
   - 同家族的得 1000 分，粗體相同加 100 分，斜體相同加 50 分。
3. **最接近的本機字型**：依原字型是中文襯線、中文無襯線、襯線、等寬或無襯線，從固定的後備清單挑選，得 500 分減 10 × 清單中的位置。

主行程依分數取前 3 個（`MAX_TRIED_FONTS`），讀檔後以位元組交給 worker 準備子集（`PrepareTextBox`，和文字方塊相同，ADR 0018）。字型被拒絕（缺字、不可嵌入、可變字型、彩色字型等）就換下一個；全部不行就以 `fontUnavailable` 拒絕。使用者在編輯器自己選了字型時，只試那一個；它是原字型的同家族字型時，不算替代。

回傳的 `PreparedTextLine` 包含：

- `model`：準備好的子集；用原字型時為 `null`。
- `fontName`：字型名稱。
- `substituted`：既不是原字型，也不是同家族字型。
- `viewOnly`：授權只允許檢視與列印。
- `width`：新字畫出來的寬度（點）。

子集跟文字方塊的一樣存在 `TextBoxes`，所以復原、重做與當機還原日誌（`textBoxes`）都帶得到；沒有編輯用到的子集會被清掉。

### 3. 套用（`Edit::EditTextLine`）

1. 主行程檢查 `modify` 權限與頁碼，驗證 `expected` 與 `text`：不得空白、不得超過 4096 位元組、不得含控制字元或雙向覆寫字元。指定了 `model` 時，必須是這份文件保留的子集。
2. Worker 再列一次這一頁，找到同編號、且文字仍是 `expected` 的那一行；不符就以 `InvalidEdit` 拒絕，頁面不變。
3. 再對一次字形。字形都在頁面自己的內容裡時，用不複製 Form 的走訪移除；否則用 `instance_forms: true` 的走訪移除，讓這一頁畫的每個 Form 都換成這一頁專用的副本（其他頁保留原物件）。移除時，每個被拿掉的字形都必須是列出來的那一個（`is_listed_glyph`：字元相同、起點相差不到 0.01），而且拿掉的數量要等於列出的數量。
4. 在頁面內容最後加上獨立的 `q … Q`：每個起點各一組 `BT … ET`，用第一個字形的矩陣（方向、字級、傾斜與水平縮放）、填色與不透明度（需要時加一個 ExtGState），字型用原字型或準備好的子集。頁面的 `/Resources` 是間接物件，或繼承自頁面樹時，會先複製一份放在頁面上再加字型；mupdf-rs 的 `PdfObject::clone()` 是深層複製，所以寫入後一律重新取一次字典。
5. 最後再讀一次頁面：新字必須從原來的起點讀得出來（忽略空白）。用準備好的子集時，依它的 `ToUnicode` 預期讀到的字：同一個 CID 對應多個字元時，`ToUnicode` 只記第一個。
6. 第 3 步之後任何檢查失敗都回報內部錯誤（`EditNotVerified` → `Internal`），主行程會重新開啟文件並重做之前的編輯，這一筆不會留下（ADR 0013）。

每次編輯都是一次可以 `Ctrl+Z`／`Ctrl+Y` 的編輯，存檔走既有的安全重寫流程。從不使用 `pdf_redact_page`：它會拿掉範圍內的所有連結與註解，以及底下其他的字（POC #725）。

### 4. 畫面

- 工具列的「編輯文字」按鈕、「⋯」選單與命令面板（`Ctrl+K`）都能開關這個工具。已簽章的文件、或作者禁止修改的文件，按鈕與選單項目會停用，並在提示中說明原因。
- 開著工具時，頁面上方有一條說明列，`Esc` 關閉工具。每一行字是一個可以用 `Tab` 到達的按鈕，依閱讀順序排列；不能改的行用虛線框，點了會在狀態列說明原因。
- 點一行字或按 `Enter`，會在原位開啟 `InlineTextEditor` 的純文字模式（和 #749 共用，沒有字型與樣式工具列）：
  - **按 Enter**：先把新字正規化（去掉頭尾空白，字與字之間的半形空白、Tab、換行都變成一個空白；全形空白保留），再呼叫 `prepare_text_line`。編輯器沒有話要說時，就直接套用。
  - **編輯器有話要說時**：
    - 有字型替代了原字型（一定標示「已替代：<字型名稱>」，ADR 0036）；
    - 字型授權只允許檢視與列印；
    - 新字比原來那一行長（超過 0.5 pt）；
    - 新字長到超出 `room`，也就是會碰到右邊的字或超出頁面。

    這時編輯器保持開啟並顯示說明（`KEEP_EDITING`，不算錯誤），再按一次 Enter 才套用。發生替代時會出現「字型」選單，可以改選別的已安裝字型；改選之後要重新準備。
  - **按 Esc**：取消，焦點回到這一行的按鈕。只改了空白時，什麼都不做。
  - **失敗時**：編輯器保持開啟，並顯示原因：這一行剛才變了（`invalidArgument`）、沒有字型能顯示這些字、已簽章、禁止修改、需要先存檔（`limitExceeded`）等。
- 存檔、關閉分頁或視窗前，開著的編輯器會先送出（`edits.registerFlusher`）；這時若還在等使用者再按一次 Enter，存檔就會停下來。

## 已知限制

- 一次一行，不重排：改長了可能蓋到右邊的字（編輯器會提醒）；改短了會留下空白。
- 只做橫書，直書列為不能改。只能改 `0 Tr` 的字；`1`–`7 Tr` 每一種都偵測得到並拒絕（worker 測試逐一涵蓋），所以 `4`–`6 Tr` 不是已知限制。
- 編輯器是與頁面對齊的方框，旋轉或傾斜的行也是在水平的方框裡打字，但寫回頁面時會保留原來的方向。
- **檢查 Form 裡的一行會留下未引用的副本**：例如按 Enter 準備新字時，會以 `instance_forms: true` 走訪，產生沒有任何物件引用的 Form 副本。完整重寫存檔時這些副本會被丟掉，但交叉參考表會把它們的編號列為 free；其他物件逐位元組相同（`listing_lines_changes_nothing_in_the_document`）。只列行不會產生副本。
- 第 3 步的移除數量檢查與第 5 步的讀回檢查是防禦用的：沒有故障注入，測試觸發不到。讀回檢查在開發時抓到過深層複製造成的錯誤（新字讀回 `U+FFFD`）。
- 同一個字畫超過 8 次的行不能改。
- 原字型是依 MuPDF 給的名稱找回字型物件；頁面（含 Form）上有兩個同名的字型物件時分不出是哪一個，就不用原字型，改用本機字型。讀不出字的判斷也依名稱：同名的字型只要有一個讀不出，那個名稱的行都不能改；有猜字字型的頁面上，MuPDF 換上的字型畫的行一律不能改，即使原來的字型讀得出來。

## 測試與安全檢查

- **合約**：`ipc_contract::validate` 測空白、過長、控制字元與行數上限；`fuzz_seeds` 寫入 `GetEditableLines`、`CheckEditableLine`、`EditableLines`、`EditableLineChecked` 與 `Edit::EditTextLine` 的種子。
- **Worker**：
  - 單元測試在 `edit_text.rs`：讀回、`ToUnicode` 解析、Windows-1252、字形拒絕、移除守門、只能猜字的 Type 0 字型。
  - 整合測試在 `crates/pdf_worker/tests/edit_text_line.rs`，共 20 項，存檔後都過 `qpdf --check`：
    - 用原字型與用準備好的子集修改；連結、註解、背景字與上下行都保留；
    - 用 `pdf_redact_page` 會拿掉這些的對照組；
    - 過期的行與編號；
    - 不能改的行：`1`–`7 Tr`、Type 3、直書，以及自訂編碼又沒有 `ToUnicode` 的簡單字型與 Type 0 字型；沒有猜字字型的頁面上，內建字型畫的行仍可以改；
    - 簽章與禁止修改；
    - Form（接在頁面字之後、在 `cm` 底下、帶 `/Matrix`、同一個 Form 畫兩次、另一頁共用）；
    - 只列行不改文件；
    - 頁外字形；
    - `/Rotate 90`、傾斜與水平縮放；
    - 半透明；
    - 繼承的 `/Resources`；
    - 假粗體；
    - 蓋在這一行上的字；
    - 同一基線的下一格；
    - 旋轉的字母；
    - 同起點的大字與小行；
    - 外框在起點上方的字母。
  - 突變測試：每一道守門各改壞一次，都有測試變紅，包括字元、起點、帶子、字級、方向、移除守門、內縮歸零，以及猜字規則的四個部分（已知字集、`ToUnicode` 串流、依名稱、換上的字型）。把移除改成 `pdf_redact_page`（對這一行的矩形）時，6 項整合測試變紅：上一行、蓋在這一行上的字、旋轉的字母等被一起拿掉。
- **主行程**：
  - `src-tauri/src/documents.rs`：用原字型與準備好的子集修改、復原、重做、當機還原日誌與還原，以及禁止修改、已簽章、過期的行、不存在的子集。
  - `src-tauri/src/text_lines.rs`：家族鍵、別名、後備清單、評分、寬度上限。
- **Fuzz**：`fuzz/fuzz_targets/edit_document.rs` 加入 `EditTextLine`：從頁面實際列出的行挑一行修改，有時帶樣本子集。
- **畫面**：
  - `src/features/editText/EditText.test.tsx`：開關、列行、拒絕原因、輸入法、`Esc`、正規化、原字型直接套用、替代與改選字型、太長與碰到右邊、驗證與錯誤、簽章與禁止修改、整頁不能改，並附 axe 檢查。
  - `src/features/editText/model.test.ts`：正規化、驗證、行長、說明、錯誤訊息。
- **E2E**：`tests/e2e/edit-page-text.spec.ts` 在真正的 app 裡打開 `benign/contract-v1.pdf`，把第 1 條的「Alpha Corp」改成「Delta Corp」（用原字型，按一次 `Enter`）。接著搜尋、復原、重做，另存複本後重開。結果：新字搜得到，舊字搜不到，其他行都還在，改過的那一行還可以再改。
