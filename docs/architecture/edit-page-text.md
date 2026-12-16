# 編輯頁面上原有的文字（B7-13、B7-14）

**做法決定**：[ADR 0036](../adr/0036-edit-existing-text.md)（一次改一行，以 fork 的內容過濾移除舊字，新字用原字型、本機同款字型或最接近的本機字型並標示「已替代」）、[ADR 0037](../adr/0037-scan-edit-writes-recognised-text.md)（只有記憶體 OCR 文字的掃描頁改一行時，將該頁其餘辨識出的水平行寫入 `3 Tr` 隱形文字層，並讓編輯與復原日誌攜帶該頁辨識文字以確保重播確定性）、[ADR 0018](../adr/0018-text-boxes-and-fonts.md)（字型只以位元組交給 worker，畫面拿不到路徑）、[ADR 0013](../adr/0013-editing-and-saving.md)（型別化編輯、復原與存檔）。

「編輯文字」工具讓使用者點頁面上的一行字，就地改成別的字：頁面上的舊字形真的被拿掉，新字從這一行原來的起點、沿原來的方向畫上去，保留字級、顏色、不透明度、旋轉、傾斜與水平縮放。一次改一行，不重排段落，只做橫書。除了原生文字（B7-13，#750），也支援已有隱形 `3 Tr` 文字層的單圖掃描頁，以及僅有記憶體 OCR 辨識文字的單圖掃描頁（B7-14，#751、ADR 0037）。只改隱形文字層而不改畫面像素的「修正辨識的文字」（B7-12，[correct-recognised-text.md](correct-recognised-text.md)）是另外的功能。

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
    GetEditableLines / CheckEditableLine / GetOcrPageText / PrepareTextBox / Edit::EditTextLine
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
  - `renderMode`：不是 `0 Tr` 的字，也就是描邊、隱形（不在可編輯掃描圖上的 `3 Tr`）、裁切。
  - `unplaceable`：矩陣退化（行列式小於 `1e-6` 或含非有限值），或同一個字畫了超過 8 次。
  - `scanImageFormat`：掃描頁的圖片格式不支援就地修改（例如 `/SMask`、`/Mask`、`/ImageMask`、非預設 `/Decode` 或 `ICCBased /Range`、Indexed／CMYK／Lab、16 位元、JBIG2／CCITT／JPEG 2000／RunLength 等）。
  - `scanImageLayout`：掃描頁版面不符單圖條件（多張圖片、含有 Form XObject、同一張圖畫了超過一次、或圖片有非 90° 倍數旋轉／歪斜）。
  - `scanLineSkewed`：掃描頁的隱形文字行有傾斜或歪斜。
  - `scanImageTooLarge`：掃描頁圖片超過解碼上限（> 3,600 萬像素或任一邊 > 65,535 px）。
- **整頁不能改**（`EditableLinesUnusable`）：
  - `signed`：文件有數位簽章；
  - `notAllowed`：作者以 `/P` 禁止修改（ADR 0013 的權限）；
  - `ocrWaiting`：掃描頁尚未辨識或正在辨識中；
  - `ocrFailed`：掃描頁辨識失敗；
  - `ocrTimedOut`：掃描頁辨識逾時。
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

### 5. 掃描頁（B7-14，#751、ADR 0037）

掃描頁在符合安全與無損條件下，不論是原本就帶有 `3 Tr` 隱形文字層（例如經本 app 的「另存為可搜尋的 PDF」或其他 OCR 工具產生），或是只有工作階段記憶體裡的 OCR 辨識文字（ADR 0037），都可以直接用「編輯文字」改其中一行：

- **偵測與版面／格式檢查**：
  - `content_text` 開啟 `PRESERVE_IMAGES` 讀出頁面的圖片區塊（`TextBlockType::Image`）。一頁（含繼承的 `/Resources`）必須恰有 1 個 Image XObject、0 個 Form XObject、該圖只畫一次、頁面內容未繪製行內圖片（`BI … EI`）且該圖區塊的像素寬高與 `/XObject` 的 `/Width`、`/Height` 一致，且影像變換矩陣為軸對齊或 90°／180°／270° 旋轉（可含翻轉，不可歪斜）；否則落在圖片上的掃描行（`3 Tr` 頁與僅有記憶體 OCR 的頁皆適用）以 `scanImageLayout` 拒絕。
  - 圖片先檢查尺寸上限（`compress::MAX_PIXELS = 36_000_000`、`compress::MAX_SIDE = 65_535`），超過以 `scanImageTooLarge` 拒絕。
  - 支援的格式：8 位元灰階／RGB（含 `N = 1` 或 `3` 且 `/Range` 為預設 `[0 1 …]` 的 `ICCBased`）的 `DCTDecode`（JPEG）或 `FlateDecode`，以及 1 位元灰階無壓縮或 `FlateDecode`。有 `/SMask`、`/Mask`、`/ImageMask`、非預設 `/Decode`、Indexed／CMYK／Lab、16 位元，或 JBIG2／CCITT／JPEG 2000／RunLength 等壓縮的圖片一律以 `scanImageFormat` 拒絕。
  - 已有 `3 Tr` 文字層的頁面：只有四個角都落在圖片內（容許 1 pt 邊界誤差）且水平／垂直對齊的 `3 Tr` 行才標記為 `scanned: true`；有傾斜或歪斜的掃描行以 `scanLineSkewed` 拒絕；落在圖片外的 `3 Tr` 維持 `renderMode`。
  - 隱形文字的 `continues` 規則依字元四邊形高度分組，使 `searchable_copy`（`GlyphLessFont` 逐字調整 `Tz`）產生的整行不會被拆成單字元。
- **僅有記憶體 OCR 的掃描頁（ADR 0037）**：
  - 頁面本身沒有任何內容文字（不計註解與文字方塊）且記憶體已有 OCR 辨識結果時，`GetEditableLines` 直接列出辨識行（`id` 為行索引、`scanned: true`、`memoryOcr: true`，套用同一套直書、傾斜、版面、格式與像素上限檢查，且行數受 `MAX_OCR_EDIT_LINES = 5_000` 限制）。若該頁正在等待或進行 OCR、辨識失敗或逾時，則分別回傳 `OcrWaiting`、`OcrFailed` 或 `OcrTimedOut`；開啟「編輯文字」期間 OCR 完成時，`PageEditableLines` 會隨 `textVersion` 自動重新載入。
  - `apply_edit` 拒絕任何由前端傳入的 `ocrLines`（`InvalidArgument`）。收到 `Edit::EditTextLine` 時，主行程先向 worker 發送 `WorkerRequest::GetOcrPageText`；若該頁無自有文字且記憶體有 OCR 文字，worker 回傳 `PageText`（`recognised: true`），主行程驗證（`PageText::validate` 與 `check_ocr_edit_lines`）後把 `ocr_lines` 填入要套用與記錄的 `Edit::EditTextLine`，先做 `Journals::check`（超過 `MAX_JOURNAL_BYTES = 4 MiB` 立即回報 `LimitExceeded` 且不動文件），再交給 worker 執行並記入編輯歷史與當機復原日誌（ADR 0037 明示的 ADR 0015 例外）。
  - Worker 套用帶有 `ocr_lines` 的 `EditTextLine` 時，**完全以 `ocr_lines` 為準、不讀取 `self.ocr`**（確保 `Revert`、worker 重啟與當機還原時即使尚未重新 OCR 仍能確定性重播）：確認頁面仍無自有文字且圖片與目標行相符後，依同一套像素覆蓋流程產生新圖片 XObject，再透過 `searchable_copy::build_page_text_stream` 與共用 `GlyphLessFont`（`resolve_glyphless_font`／`ensure_page_font_resource`，跨多頁編輯共用同一字型物件）把**除了被改這一行以外**的可寫入方向（左到右橫書與上到下直書，±45° 內）辨識行寫成 `3 Tr` 隱形文字層（其他方向略過，與「另存為可搜尋的 PDF」一致），接著寫入可見的新字、以 `append_page_content_isolated` 附加、讀回驗證，最後呼叫 `ocr_forget_page` 清除該頁記憶體 OCR 快取。
  - 編輯後，該頁不再被當作僅記憶體 OCR 頁（狀態列不再顯示「此頁文字由 OCR 辨識」）；若 `Ctrl+Z` 復原，該頁回復原狀（不保留寫入的 `3 Tr` 與新字），由自動 OCR 或手動 OCR 依常規處理。
  - 典型頁面（40 行，英文約 2,480 字元／中文約 1,600 字元）在復原日誌裡增加約 19–22 KiB（不到 4 MiB 上限的 0.6%）。
- **字型與畫面**：`CheckEditableLine` 對掃描行（含僅記憶體 OCR 頁）一律回傳 `original: false` 與空白字型特徵，由主行程依後備清單挑本機字型做成子集；前端一律顯示「已替代：<字型名稱>」並開放字型選單，另附上「底色有花紋或線條時，可能留下痕跡。」。若 `memoryOcr` 為真，頁面工具列說明區與編輯器提示另顯示「這一頁辨識出的其他文字也會一起存進檔案（看不見，用於搜尋與複製）。」。
- **像素覆蓋與新物件寫回**：
  - 透過 MuPDF 影像區塊的 `ctm.invert()`（已含 PDF 下到上轉上到下的 Y 翻轉，對任意 `/Rotate`、水平／垂直翻轉與 90°／180°／270° 圖片旋轉皆一致）把行的四邊形轉回影像像素座標，四邊各外擴 `2 px`（`SCAN_FILL_PAD_PX`）。
  - 已有 `3 Tr` 文字層的頁與僅記憶體 OCR 頁皆經 `prepare_scan_image_edit` 處理像素覆蓋：紙張底色取外圍 `4 px`（`SCAN_RING_PX`）環狀區域各色版的中位數；墨色在填色前取框內最暗 5% 像素的中位數（1 位元圖則直接取紙色的反色）。兩者皆以 `SCAN_MAX_COLOR_SAMPLES`（`16_384`）為抽樣上限：不超過上限時逐像素全採，超出上限時等間隔均勻抽樣，避免與整張圖同大的框佔用大量記憶體。
  - 以紙色填平框內像素後重新編碼：JPEG 以 `compress::encode_jpeg_preserving` 讀取原串流 DQT 量化表與 SOF 取樣倍率重新編碼（表的編號不在 0–3 或讀不到時，改用品質 90），使箱外區域在實測 200 dpi 掃描件上的平均絕對誤差（MAD）僅約 `0.0016`；Flate 與 1 位元圖只動框內位元組／位元並以 `/FlateDecode` 重新壓縮，箱外逐像素完全不變。
  - 一律呼叫 `add_stream` 建立新的間接圖片物件，並在複製頁面自己的 `/Resources` 與 `/XObject` 字典後替換該頁引用（`replace_page_xobject`），絕不原地修改原圖片物件，確保兩頁共用同一張圖時另一頁不受影響。
  - 已有 `3 Tr` 文字層的掃描頁以 `filter_text` 確認並移除原本的 `3 Tr` 字形；僅記憶體 OCR 的掃描頁則直接省略被改行的 `3 Tr` 輸出。兩者皆依行高 × `0.80`（`SCAN_FONT_SIZE_RATIO`）與所選字型子集的 ascent／descent 定位基線，在頁面內容末尾加上隔離的 `q … Q` 可見字（以取樣墨色填色），最後再讀回驗證新字確實出現在原位置。
- **復原、重做與當機還原日誌**：`Edit::EditTextLine` 新增選用的 `ocr_lines`（`#[serde(default, skip_serializing_if = "Option::is_none")]`、`#[ts(skip)]`），對已有文字的頁面不寫出，完全相容 #768 與既有日誌；日誌不存圖片位元組，復原或重做時由 worker 依同一演算法重算，且重播產出逐位元組相同。

## 已知限制

- 一次一行，不重排：改長了可能蓋到右邊的字（編輯器會提醒）；改短了會留下空白。
- 只做橫書，直書列為不能改。非掃描頁只能改 `0 Tr` 的字；`1`–`7 Tr` 每一種都偵測得到並拒絕（worker 測試逐一涵蓋），所以 `4`–`6 Tr` 不是已知限制。
- 掃描頁以箱外環狀中位數當底色填平舊字，若底色有花紋、格線或漸層，改過的地方可能留下色塊痕跡。
- 掃描頁目前只支援單圖、無 Form、軸對齊／90° 倍數旋轉、8 位元灰階／RGB JPEG 或 Flate 及 1 位元灰階無壓縮／Flate，且不支援傾斜的掃描行。
- 僅有記憶體 OCR 的掃描頁在編輯一行時，將該頁其餘辨識文字寫成 `3 Tr` 隱形文字層只寫入左到右橫書與上到下直書（±45° 內），其他方向略過（與「另存為可搜尋的 PDF」相同）。
- 編輯器是與頁面對齊的方框，旋轉或傾斜的行也是在水平的方框裡打字，但寫回頁面時會保留原來的方向。
- **檢查 Form 裡的一行會留下未引用的副本**：例如按 Enter 準備新字時，會以 `instance_forms: true` 走訪，產生沒有任何物件引用的 Form 副本。完整重寫存檔時這些副本會被丟掉，但交叉參考表會把它們的編號列為 free；其他物件逐位元組相同（`listing_lines_changes_nothing_in_the_document`）。只列行不會產生副本。
- 第 3 步的移除數量檢查與第 5 步的讀回檢查是防禦用的：沒有故障注入，測試觸發不到。讀回檢查在開發時抓到過深層複製造成的錯誤（新字讀回 `U+FFFD`）。
- 同一個字畫超過 8 次的行不能改。
- 原字型是依 MuPDF 給的名稱找回字型物件；頁面（含 Form）上有兩個同名的字型物件時分不出是哪一個，就不用原字型，改用本機字型。讀不出字的判斷也依名稱：同名的字型只要有一個讀不出，那個名稱的行都不能改；有猜字字型的頁面上，MuPDF 換上的字型畫的行一律不能改，即使原來的字型讀得出來。

## 測試與安全檢查

- **合約**：`ipc_contract::validate` 測空白、過長、控制字元、行數上限與 `check_ocr_edit_lines`（非空、≤ `MAX_OCR_EDIT_LINES = 5_000`、總字數上限、每行檢查、`OcrPageText` 的 `recognised` 檢查）；`fuzz_seeds` 寫入 `GetEditableLines`、`CheckEditableLine`、`GetOcrPageText`、`OcrPageText`、`EditableLines`（含掃描行、`memory_ocr: true` 與 `OcrWaiting`/`OcrFailed`/`OcrTimedOut`）、`EditableLineChecked` 與 `Edit::EditTextLine`（含 `ocr_lines`）的種子。
- **Worker**：
  - 單元測試在 `edit_text.rs`：讀回、`ToUnicode` 解析、Windows-1252、字形拒絕、移除守門、只能猜字的 Type 0 字型，以及記憶體 OCR 的整頁狀態（`OcrWaiting`/`OcrFailed`/`OcrTimedOut`）與直書／傾斜行拒絕。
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
  - 掃描頁整合測試在 `crates/pdf_worker/tests/edit_scanned_text.rs`，共 15 項，存檔後都過 `qpdf --check`：
    - 米色紙 JPEG 語料（`benign/scanned-text-layer-jpeg.pdf`）修改、箱外近似無損、舊字像素清除、搜尋更新、重播逐位元組相同；
    - 1 位元 Flate 語料（`benign/scanned-text-layer-1bit.pdf`）修改、箱外逐像素相同、舊字清除、維持 `/FlateDecode`、重開後已改行成為一般字且其餘掃描行仍可改；
    - 兩頁共用同圖時只改當頁（新間接物件）、另一頁逐位元組不變，且連結與註解保留；
    - 各種不支援格式／版面／斜行／超大圖拒絕（`/SMask`、`/Mask`、`/ImageMask`、非預設 `/Decode`、Indexed／CMYK／Lab、16 位元、RunLength／JBIG2／CCITT／JPX、多圖、Form、畫兩次、斜放／歪斜圖片、斜行、超過像素／邊長上限、圖外 `3 Tr`）；
    - 另存為可搜尋 PDF（`GlyphLessFont` 逐字 `Tz`）重開後整行不拆開且可編輯；
    - 8 位元 Flate RGB／Gray 與 `ICCBased`（N=1）箱外逐像素不變；
    - `/Rotate 90`、垂直翻轉圖與旋轉 90° 的圖片皆正確對應像素；
    - 200 dpi 擬真雜訊 JPEG 掃描頁箱外 MAD < 0.02（實測 `0.00159`）；
    - 行內圖片（`BI … EI`）搭配未繪製的 `/XObject`（含寬高相同與不同）一律以 `ScanImageLayout` 拒絕，含 `"(BI)"` 字串的一般掃描頁不受誤判（已有文字層與僅記憶體 OCR 掃描頁皆測）；
    - 與整張圖同尺度及滿版無邊框（環狀區域為空）的掃描行可正常編輯且框外逐像素不變；
    - 僅記憶體 OCR 掃描頁編輯一行後：新字可見且可搜尋、其餘行寫入 `3 Tr` 且 `GetRecognisedWords` 不重複出現被改行、該頁 `recognised` 轉為 `false` 且編輯後可繼續改其餘行、存檔重開無需 OCR 仍可搜尋與編輯；
    - 兩頁僅記憶體 OCR 掃描頁各改一行後，跨頁共用同一個 `GlyphLessFont` 間接物件；
    - 復原／重播不依賴 worker 記憶體 OCR：在未跑 OCR 的新 worker 上以 `ocr_lines` 重播產生逐位元組相同的結果，且 `Revert` 還原為無文字頁；
    - 辨識逾時回報 `OcrTimedOut`，且有文字方塊註解（無頁面自有文字）的掃描頁上 `GetOcrPageText` 仍回傳記憶體 OCR 文字。
  - 突變／負向對照測試：原生文字的每一道守門各改壞一次，都有測試變紅；把移除改成 `pdf_redact_page` 時 6 項整合測試變紅。掃描頁把填色方框寬高各加倍時，8 位元 Flate RGB 逐像素與 200 dpi JPEG 箱外誤差測試變紅；把圖片改為原地覆寫原物件時，兩頁共用同圖測試變紅；把被改行誤寫進 `3 Tr` 時，不重複搜尋／`GetRecognisedWords` 測試變紅；把重播改讀 `self.ocr_text(index)` 時，無記憶體 OCR 重播測試變紅。
- **主行程**：
  - `src-tauri/src/documents.rs`：用原字型與準備好的子集修改、掃描頁修改／復原／重做／當機還原（含僅記憶體 OCR 掃描頁，確認 `GetOcrPageText`、復原日誌保留 `ocrLines`、復原／重做／未跑 OCR 當機還原與 `LimitExceeded` 保護，且日誌不存圖片位元組）、拒絕前端傳入 `ocrLines`、#768 日誌反序列化與重播相容、以及禁止修改、已簽章、過期的行、不存在的子集。
  - `src-tauri/src/recovery.rs`：缺少 `ocrLines` 舊日誌反序列化相容、無效或超過 `MAX_OCR_EDIT_LINES` 的日誌拒絕、超過 4 MiB 上限拒絕，以及典型 40 行中英文頁面日誌增量實測。
  - `src-tauri/src/text_lines.rs`：家族鍵、別名、後備清單、評分、寬度上限。
- **Fuzz**：`fuzz/fuzz_targets/edit_document.rs` 加入 `EditTextLine`：從頁面實際列出的行挑一行修改，有時帶樣本子集。
- **畫面**：
  - `src/features/editText/EditText.test.tsx`：開關、列行、掃描行替代與底色提示、僅記憶體 OCR 頁的 ADR 0037 說明（工具列與編輯器）、`textVersion` 更新自動重載、拒絕原因（含掃描圖片格式／版面／傾斜／過大）、`ocrWaiting`／`ocrFailed`／`ocrTimedOut` 提示、輸入法、`Esc`、正規化、原字型直接套用、替代與改選字型、太長與碰到右邊、驗證與錯誤、簽章與禁止修改、整頁不能改，並附 axe 檢查。
  - `src/features/editText/model.test.ts`：正規化、驗證、行長、說明（含掃描行必顯示替代）、錯誤訊息。
- **E2E**：`tests/e2e/edit-page-text.spec.ts` 在真正的 app 裡打開 `benign/contract-v1.pdf`、`benign/scanned-text-layer-jpeg.pdf` 與去除 `3 Tr` 文字層的 1 位元掃描檔，驗證原生文字、已有文字層掃描頁與僅記憶體 OCR 掃描頁的自動辨識、ADR 0037 提示、就地修改、搜尋其他行、復原、重做與另存複本後關閉自動 OCR 重開仍可搜尋。
