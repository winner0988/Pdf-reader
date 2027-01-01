# 掃描頁的文字辨識（B2-10）

工作卡 [#142](https://github.com/winner0988/Pdf-reader/issues/142)；規格 §2「OCR 引擎」；決定見 [ADR 0015](../adr/0015-ocr.md)（Tesseract，用 MuPDF 內建、worker 已經連結的那一份，在該文件自己的 worker 中辨識，沙盒不放寬）。

這份文件說明辨識的做法、worker 與主行程之間的訊息、結果放在哪裡與各項上限，接著是主行程（語言資料、排程）與畫面（狀態列、「此頁文字由 OCR 辨識」）。

## 流程

```mermaid
sequenceDiagram
  participant M as 主行程
  participant W as worker 的請求迴圈
  participant T as 辨識執行緒（Tesseract）
  M->>W: OcrLoad { language, data }
  W->>T: 載入語言（從記憶體，worker 不開檔案）
  W-->>M: OcrLoaded
  loop 每一頁
    M->>W: OcrPage { doc, page_index, max_millis }
    W->>W: 是掃描頁嗎？是就畫成灰階圖
    W->>T: 排進佇列
    W-->>M: OcrChecked { Queued }
  end
  Note over W,T: 辨識在背景進行，請求迴圈照常回應渲染
  M->>W: OcrPoll
  W-->>M: OcrPolled { finished, waiting }
  M->>W: GetPageText／SearchPage
  W-->>M: 有文字層的頁面照舊；掃描頁是辨識出的文字（recognised）
```

語言要到第一個掃描頁出現時才載入（`OcrPage` 對掃描頁回 `NoLanguage`，主行程這時才送 `OcrLoad`）：大多數文件沒有掃描頁，它們的 worker 不載入任何語言（約 40 MB 與一次載入的時間）。

## 掃描頁

`PdfDocument::ocr_is_scan`：頁面**沒有文字**（文字層裡沒有空白以外的字元），且**圖片涵蓋至少一半的頁面**（MuPDF 的文字抽取以 `PRESERVE_IMAGES` 回報圖片區塊與位置）。兩者都符合才辨識：

- 有隱藏文字層的掃描檔（別的軟體辨識過）有文字，不再辨識；
- 只有向量圖形或文字轉成外框的頁面不是掃描頁（沒有圖片），不辨識；
- 判斷「不是」的頁面會記起來，不再重複檢查。

## 歪斜估計、轉正與去噪（#596）

掃描檔常有輕微歪斜或孤立雜點，使 Tesseract LSTM 辨識率顯著下降（例如 5° 歪斜可能使整行文字漏失，10° 甚至完全無法辨識）。在將頁面圖片送入 Tesseract 前，先在 `engine/ocr.rs` 與 `engine/deskew.rs` 進行純 Rust 的歪斜估計、轉正與去噪：

- **Leptonica 調查**：MuPDF 內部雖然編譯了 Leptonica（供 Tesseract 使用），但 `mupdf-sys` 的 `build.rs` 僅以 bindgen 匯出 `fz_*`、`pdf_*` 等符號，完全排除了 Leptonica 的 `pix*` 符號。若要透過 Leptonica 進行 deskew，需要修改 fork 的 `mupdf-rs` 或增加 C 依賴與 FFI 綁定，違反不增加 C 依賴與 fork 穩定的原則。因此全部演算法皆以純安全 Rust 實作（無 `unsafe`）。
- **歪斜角度估計（Projection Profile）**：
  - 先將輸入灰階圖片等比例縮小至長邊最大 1,000 像素以確保估計效能（單頁估計時間在 debug 建置約 50 ms，release 建置約 4 ms，遠低於 200 ms 上限）。
  - 使用 Otsu 自動門檻法將縮圖二值化為前景黑字與背景白底。
  - 計算水平投影輪廓的平方和（投影峰值越高表示文字行越水平整齊）：先以粗略掃描（$-15^\circ \sim +15^\circ$，步進 $0.5^\circ$），再於最佳角度周圍以精細掃描（$\pm 0.45^\circ$，步進 $0.05^\circ$）找出最佳歪斜角度。
- **轉正門檻**：
  - 只有在 $|\theta| \ge 0.5^\circ$ 時才進行轉正。若小於 $0.5^\circ$，判定為未歪斜，維持原始圖片與單位幾何變換，不做任何多餘旋轉或重新取樣。
- **轉正與座標還原**：
  - 轉正時不對點陣圖做耗損畫質的有損插值，而是透過 MuPDF 重新以包含旋轉與位移的變換矩陣（圍繞頁面中心旋轉並平移至裝置座標原點 $(0, 0)$）重新渲染向量/掃描內容，並重新計算 `scale` 滿足 1,600 萬像素與邊長 12,000 像素上限。
  - 將轉正時的逆向仿射變換矩陣（inverse affine transform）存入 `Geometry.transform`。辨識完成後，Tesseract 回傳的字元外框（character quads）透過該變換矩陣換算回原始頁面未旋轉的座標系統，確保選取、搜尋與標示位置完全吻合原始頁面（中心誤差小於 1 個字元高度，實測 $< 2.6$ pt）。
- **孤立雜點去噪（Denoise）**：
  - 檢查圖片中的孤立黑點（8 鄰域皆為白色或邊界），只有在每百萬像素超過 100 個孤立黑點時才啟動過濾將雜點清除。乾淨頁面不會改變任何像素。

## 辨識

`crates/pdf_worker/src/ocr.rs` 是 OCR 唯一有 `unsafe` 的模組：Tesseract 的 C API（只用 LSTM，`OEM_LSTM_ONLY`、`PSM_AUTO`）與 MuPDF 的四個函式（`fz_new_context_imp`、`fz_drop_context`、`fz_set_leptonica_mem`、`fz_clear_leptonica_mem`，讓 Leptonica 用 MuPDF 的 context 配置記憶體）；每個 `unsafe` 區塊都寫了為什麼安全。

- **一次一個**：MuPDF 以一個全域變數記住 Leptonica 用的 context，所以一個行程同時只有一個 `Recogniser`（第二個得到 `Busy`）。
- **語言資料從記憶體載入**（`TessBaseAPIInit5`），Tesseract 不開任何檔案。
- **圖片**：頁面（不含註解與表單欄位，那些不是掃描的內容）以灰階、200 dpi 畫出；太大的頁面縮小到不超過 1,600 萬像素、一邊不超過 12,000 像素（`engine/ocr.rs`）。辨識器本身也拒絕大於 4,000 萬像素或一邊超過 12,000 的圖片。
- **時間**：每頁最多 `max_millis`（上限 `MAX_OCR_PAGE_MILLIS`，5 分鐘），用 Tesseract 的 monitor 的 deadline；逾時的頁面回 `TimedOut`，不保留部分結果。另有取消旗標：`OcrStop`、換語言、關閉時，Tesseract 在下一個字就停。
- **每個字元的位置**：以結果迭代器逐字取得文字與外框（像素），除以解析度、加上頁面的左上角，換成頁面座標（原點在左上、y 向下，與文字層、搜尋相同）。LSTM 的字元外框是估計的，寬度不精準，但由左至右不倒退；選取與搜尋標示夠用。
- **直書行的字元外框**（#828）：在內附的 Tesseract 5.5.2（`OEM_LSTM_ONLY`）中，直書區塊（`TessPageIteratorOrientation` 回報 `WRITING_DIRECTION_TOP_TO_BOTTOM`）於 `PAGE_RES_IT::ReplaceCurrentWord` 建立 `box_word` 時留在旋轉後的內部座標，而 `PageIterator::BoundingBoxInternal` 對 `RIL_SYMBOL` 跳過 `re_rotation()`，導致負座標被截成 `left = right = 0`、`top..bottom` 帶出欄位的 x 範圍；相對地 `RIL_TEXTLINE` 有套用 `re_rotation()`，在頁面座標中正確。因此每一行先查 `TessPageIteratorOrientation`，橫書完全維持逐字外框；直書若逐字外框不可信（寬或高為 0、超出圖片或行框、或未由上往下遞增），改以該行的 `RIL_TEXTLINE` 外框維持欄位寬度並沿寫字方向由上往下均分給每個字（非中日韓字詞之間補空白）；若連 `RIL_TEXTLINE` 也缺失或退化，則略過該行而不輸出位置錯誤的字框。
- **空白**：字詞之間補一個空白（寬度為字詞間的空隙）。Tesseract 把中日韓的文字切成「詞」，詞之間並沒有空隙；有中日韓字元的交界，空隙小於行高的四分之一就不補空白，所以「隱私優先的 PDF 閱讀器」不會變成「隱 私 優 先 的…」。
- 辨識出的行交給與一般文字層相同的 `TextLayerBuilder`（清除控制字元與雙向文字控制、限制字數 `MAX_PAGE_TEXT_CHARS`），所以主行程用同一套 `validate` 檢查。
- **區塊與段落**（#855）：每一行也以 `TessPageIteratorIsAtBeginningOf` 記下它是不是 `RIL_BLOCK` 或 `RIL_PARA` 的開頭（`LineStart`），與辨識出的字一起存在 `OcrPages`；匯出 Markdown 時以此分段（[markdown-export.md](markdown-export.md#掃描頁)）。被 `TextLayerBuilder` 丟掉的行把開頭交給下一行。

## 在獨立的執行緒中

請求迴圈一次處理一個請求；辨識一頁（密集的頁面要幾秒）若在迴圈裡做，這份文件的渲染就會卡住。所以：

- 迴圈只做快的部分：判斷是不是掃描頁、把頁面畫成灰階圖（約幾十毫秒），排進 `OcrWorker` 的佇列，立刻回 `OcrChecked`。
- Tesseract 與 Leptonica 只在 `ocr_worker.rs` 的執行緒裡被呼叫；它擁有那一個 `Recogniser`（堆疊 16 MiB，優先權低於一般）。
- 結果放在佇列旁，由 `OcrPoll` 取走；主行程輪詢（沒有主動送出的訊息，所以 `worker_host` 與請求／回應的協定不變）。
- 佇列最多放 `MAX_OCR_QUEUE`（4）頁，**包括已完成但還沒被取走的**：主行程不取，就排不進新的頁面（`Full`），記憶體因此有上限（一張圖最多 16 MB）。

## 結果放在哪裡

只在該文件的 worker 的記憶體中（`PdfDocument` 的 `OcrPages`）；不寫進 PDF、不進最近開啟的檔案或復原日誌，關閉文件就丟棄（ADR 0015）。唯一例外（[ADR 0037](../adr/0037-scan-edit-writes-recognised-text.md)）：使用者在只有記憶體 OCR 文字的掃描頁套用「編輯文字」時，主行程以 `GetOcrPageText` 取回該頁辨識行並隨該筆 `Edit::EditTextLine` 存入編輯歷史與復原日誌（使復原、重做與當機還原可確定性重播），套用時將該頁其餘可寫入方向（左到右橫書與上到下直書）的辨識行寫成 `3 Tr` 隱形文字層並清除該頁記憶體中的 OCR 結果，存檔後才會寫進檔案。

- **以頁面物件的編號為鍵**，不是頁碼：頁面會被刪除、移動、插入，辨識出的文字跟著頁面走。刪除與新插入的頁面清掉它的鍵。
- **轉動頁面**（`RotatePages`）清掉那些頁面的結果（它們是以轉動前的樣子辨識的），並換新的 `epoch`：正在辨識的結果到了也丟掉，因為 `epoch` 不同。
- **復原**（`Revert`）重新開啟文件：新的 `PdfDocument`、新的 `epoch`，之前的結果都不在，主行程再要求辨識一次。
- **存檔前重新開啟**（`Reopen`，已簽章的文件，見 [saving.md](saving.md)）：頁面物件的編號相同才會取代文件，所以結果、等待中的頁面與 `epoch` 一起帶過去，不必再辨識。
- `OcrPoll` 回報完成的頁面時，用 MuPDF 的頁面查詢取得它**現在**的頁碼；頁面已經被刪除的結果直接丟掉。
- **誰用它**：`GetPageText` 與 `SearchPage` 在頁面本身沒有文字時，用辨識出的文字（`PageText.recognised` 為真，畫面據此標示「此頁文字由 OCR 辨識，可能有誤」；搜尋的 `has_text` 也為真，所以不會說「沒有文字層」）。有文字的頁面一律用它自己的文字。辨識後沒有任何字元的頁面（例如一張漸層圖）維持沒有文字，也不標示為辨識的結果。
- 搜尋的每個字元位置由文字行的外框與各字元的起點還原（`char_quads`）。
- **匯出 Markdown**（#855）：`GetPageBlocks` 在頁面本身沒有文字時，把辨識出的行依區塊與段落的開頭接成文字區塊（`source: Recognised`）；有文字的頁面一律用它自己的文字。

## 語言資料

- 一份 Tesseract 的 `.traineddata`，最多 `MAX_LANGUAGE_DATA_BYTES`（64 MiB），名稱 `is_language_name`（字母開頭，最多 32 個字母、數字、`_`、`-`）。
- **Tesseract 不防禦壞掉的檔案**：空的緩衝區會被當成資料夾名稱去讀，位移倒退會讓它配置不存在的記憶體。所以 `ipc_contract::ocr::check_language_data` 在資料靠近 Tesseract 之前檢查檔頭：項目數 23–64、各項位移從表的結尾開始、不倒退、不超出檔案，並且有 LSTM 模型、字元集與 recoder 三項（沒有的是舊的非 LSTM 檔，Tesseract 初始化會失敗）；也檢查語言的設定（第 0 項，最多 4 KiB、每行 ≤ 255 位元組），只接受官方語言資料用到的設定。worker 初始化時傳入變數把 `tessedit_load_sublangs` 設為空字串，不讓 Tesseract 從磁碟載入其他語言。已經匯入、但不符合規則的檔案，讀取時會被拒絕，要重新匯入符合的檔案。主行程在使用者匯入時檢查，worker 收到時再檢查（`Recogniser::new` 也檢查）。再往裡面（模型本身）由 Tesseract 讀：Tesseract 讀不了時以 `abort` 結束行程，不回傳錯誤，所以 fuzz 不涵蓋模型本身；壞掉的模型最壞是 worker 崩潰，主行程重啟它，不影響其他文件。
- 內附的 `eng` 與 `chi_tra`（`src-tauri/resources/tessdata`，見該資料夾的 README）：測試檢查它們的大小、雜湊值與格式。

## 升級 MuPDF 時

Tesseract 與 Leptonica 隨 `mupdf-sys` 建置，版本由 fork 的 `mupdf` =0.8.0（MuPDF 1.28.7，Artifex 維護的分支）決定。升級（本來就是安全變更）要確認：

- 上面那些 C API 函式與 `fz_new_context_imp`／`fz_set_leptonica_mem`／`fz_clear_leptonica_mem` 的簽章沒變（編譯、連結會先失敗）；
- `FZ_VERSION`（`ocr.rs`）改成新版本，否則 MuPDF 拒絕建立 context，`ocr` 的測試全部失敗；
- `ocr.rs`、`ocr_worker.rs` 與 `tests/ocr.rs` 都通過。

## 已知限制

- 直書的文字需要 `*_vert` 的語言資料（匯入後可以用）；上到下的直書行（±45° 內）與左到右的橫書行都會寫進文字層，其他方向（右到左、下到上、斜向）不寫入。沒有偵測頁面方向，轉了 90 度的掃描檔要先轉正再辨識（轉動頁面會重新辨識）。
- 一次只用一種語言；繁體中文的資料也認得英文與數字，英文的資料不認得中文。
- 搜尋「PDF閱讀器」找不到辨識結果「PDF 閱讀器」：中日韓字元與英文字母之間有沒有空白，辨識無從得知，依空隙大小猜。
- 字元外框只是估計，選取時的標示邊緣可能差幾個像素。

## 另存為可搜尋的 PDF（B4-08，#416）

決定見 [ADR 0028](../adr/0028-searchable-pdf-text-layer.md) 與 [ADR 0039](../adr/0039-vertical-ocr-text-layer.md)（選項 A）。把已經在 worker 記憶體（`OcrPages`）中辨識好的掃描頁文字寫成隱藏文字層，整份重寫為新副本，不修改原檔，副本也不自動開啟或不加入最近開啟的檔案。

- **字型**：使用 Tesseract `src/api/pdf_ttf.h` 的 573 位元組空白 TrueType 字型 `GlyphLessFont`（Apache-2.0），整份文件只嵌入一次，建為 Type0（`Identity-H`）搭配 CIDFontType2（`/DW 1000`）與 `ToUnicode` CMap（每段 `bfrange` 最多 256 個字碼且不跨低位元組邊界，每個 `beginbfrange` 區塊最多 100 筆，符合 PDF 32000-1 §9.10.3）。
- **混合排版與方向規則**：每一行以統一字級（`Tf`）與基線放置，詞與詞之間顯式寫出 U+0020 空白，逐字以縮放（`Tz`）對齊 OCR 字元寬度；超出基本多文種平面（`> U+FFFF`）的字元以 `/Span << /ActualText <FEFF…> >> BDC … EMC` 包覆 UTF-16 代理對輸出。只寫入左到右的橫書與上到下的直書（`ul → ur` 各自在 ±45° 內，直書依 ADR 0039 選項 A 沿直行旋轉為橫書文字矩陣並保持原本字序，共用同一個 `GlyphLessFont`）；右到左、下到上、斜向（含 45° 邊界）與退化的四邊形略過不寫，避免反向或錯切的辨識行打亂閱讀與複製順序。單頁字數維持 `MAX_PAGE_TEXT_CHARS` 上限。
- **頁面內容與座標**：原頁面內容串流以 `q … Q` 包覆後再附加 `3 Tr`（不可見）文字串流，確保原內容未配對的 `cm`／狀態不污染文字層；座標以 `page_to_pdf`（MuPDF `page_ctm` 的反矩陣）從頁面座標轉回 PDF 使用者空間，正確處理 `/Rotate` 與非原點 `MediaBox`/`CropBox`。原本就有文字的頁面完全不修改。
- **請求與命令**：worker 新增 `WorkerRequest::SearchableCopy` / `WorkerResponse::Searchable`；主行程新增 `searchable_copy` Tauri 命令（預設檔名 `<檔名>（可搜尋）.pdf`、拒絕覆寫原檔、拒絕加密與已簽章文件且不寫出檔案、保留機敏文件識別碼）。前端透過「⋯」選單「另存為可搜尋的 PDF…」開啟專用對話框，重用既有排程器完成辨識後呼叫 `searchable_copy` 並列出略過的頁面與原因。
- **批次處理**（B8-03，#833）：批次處理的 `BatchOperation::SearchableCopy` 對每個檔案重用與單一文件相同的 `OcrPage`、`OcrLoad`、`OcrPoll`、`OcrStop` 與 `SearchableCopy` 請求，細節與准入規則見 [batch.md](batch.md#辨識文字並另存為可搜尋的-pdfb8-03)。

## 測試

- `ocr.rs`：英文與中文的辨識、每個字元都有在圖片內的外框、直書行字框分配與退化行框略過（合成輸入，不依賴 Tesseract）、橫書與空行行為、空白圖片、尺寸不合的圖片、壞的語言資料（空的、全零、全 255、檔名文字）、載入子語言時只載入自己、一次一個、逾時與取消後可以再辨識。
- `ocr_worker.rs`：頁面座標的換算、背景辨識、佇列與取走、換語言、停止、逾時。
- `ipc_contract` 的 `ocr`：語言資料格式的各種壞法、語言設定白名單與各項限制、內附資料的雜湊值；`validate`：`OcrPolled` 的上限。
- `src-tauri` 的 `ocr_languages.rs`：帶有不接受設定的檔案拒絕（`UnsupportedSetting`）且不留檔案。
- `crates/pdf_worker/tests/ocr.rs`：真正的 worker 在沙盒中（停用 win32k 的 AppContainer），辨識掃描頁並提供文字與搜尋、不是掃描頁的頁面、沒有文字的圖片、中文、轉動與復原、刪除／移動／插入頁面、壞的語言檔、辨識時渲染照常回應、停止。

## 主行程

### 設定與語言

- **設定**（`settings.json`，見 [local-data.md](local-data.md)）：`ocrAuto`（預設開）與 `ocrLanguage`（`null` 表示由 app 決定）。沒有這兩項的舊檔用預設值；檔案裡不像語言代碼的 `ocrLanguage` 會被丟掉。
- **語言資料**（`src-tauri/src/ocr_languages.rs`）在兩個 `tessdata` 資料夾：
  - 內附的：安裝檔放在程式旁邊（`bundle.resources`）；開發與 E2E 建置由 `tauri-build` 複製到 `target/<profile>/tessdata`；
  - 匯入的：app 的資料資料夾（`PDF_READER_DATA_DIR` 或本機資料夾）下的 `tessdata`。
- 檔名是 `<代碼>.traineddata`，代碼要通過 `is_language_name`；列出時略過其他檔名、空檔與超過上限的檔案。**自動**選擇：`chi_tra`（也認得英文與數字），其次 `eng`，再其次第一個。設定指定的語言沒有安裝時用自動的。
- **匯入**（`import_ocr_language`）：對話框在主行程，路徑不到畫面。依序檢查檔名（`BadName`）、內附語言的代碼（`NameTaken`：匯入的檔案不能取代內附的）、已匯入的數量（`TooMany`，最多 `MAX_IMPORTED_LANGUAGES`＝20；取代同代碼的不算）、大小（`TooLarge`，最多 `MAX_LANGUAGE_DATA_BYTES`＝64 MiB，讀取時就限制）、格式與設定（`NotLanguageData`、`UnsupportedSetting`，`check_language_data`）；通過才經暫存檔複製進資料資料夾。壞掉的檔案不會留下任何東西。
- **讀取**交給 worker 之前再檢查一次（資料夾裡的檔案可能是手動放進去的）；只移除匯入的語言。

### 排程

`src-tauri/src/ocr.rs`：每個分頁一個 `Session`，由一條執行緒每 150 ms 走一輪（`Ocr::tick`）。

- **不打擾使用者**：文件正忙於使用者的請求（渲染、存檔…）時這一輪跳過它（`try_lock`），不等；worker 遺失時不碰它（使用者的下一個請求才會重新開啟），所以辨識不會把 worker 弄活或弄死。
- **每一步很短**：取一次結果、問 worker 最多 8 頁（約 25 ms 內；判斷不是掃描頁的頁面各花幾毫秒，那是 worker 的請求迴圈在做事，也是使用者的渲染要用的）；排進佇列的頁面要把頁面畫出來，花得久，所以它結束這一步。每份文件每 150 ms 最多這樣一步，使用者的請求最多等一小步。同時最多 `MAX_ACTIVE`（2）份文件在辨識，顯示中的分頁優先，其他的等輪到才載入語言。
- **走訪的順序**：從使用者正在看的頁面（`set_ocr_focus`）往後，繞回開頭；每頁問一次 `OcrPage`。worker 立刻回答：不是掃描頁、已經辨識過、已排隊、佇列滿了（下一步再問同一頁）。
- **語言晚一點載入**：worker 對掃描頁回 `NoLanguage` 時，才讀出語言資料、送 `OcrLoad`，然後再問同一頁；沒有掃描頁的文件到 `done` 都沒有載入任何語言。沒有可用的語言時狀態是 `noLanguage`（只有出現掃描頁的文件才會），語言匯入後從那一頁接下去，不重新走訪。換了 worker 或換了設定的語言，一樣在下一個掃描頁再載入。
- **進度**：`checked`（問過的頁數）、`scans`（其中的掃描頁）、`recognised`、`failed`；每個辨識好的頁面另外送 `ocrPage`。
- **編輯、復原、重做**會換 `DocumentId`：session 重新走訪所有頁面，worker 對辨識過的頁面立刻回答，一頁一個請求。**換了 worker**（舊的遺失後重開）則重新載入語言並重新開始。
- **狀態**（`OcrRun`）：`idle`（設定為手動，或還沒輪到）→ `running` → `done`；`stopped`（使用者停止）、`noLanguage`（沒有可用的語言，每 2 秒再找一次，因為可能剛匯入）、`failed`（語言資料被拒絕，或 worker 遺失／卡住）。**`stopped` 與 `failed` 不會自動再開始**：避免一份讓辨識崩潰的文件造成「崩潰、重開、再崩潰」的迴圈；使用者按「辨識此文件的文字」（`start_ocr`）才再試。
- **卡住**：有頁面排著、`PAGE_MILLIS`（2 分鐘）加 90 秒都沒有任何結果，就停止這個 worker（文件在使用者的下一個請求重新開啟），狀態 `failed`。worker 說沒有任何頁面排著、我們卻以為有（佇列被丟掉）時，重新問一遍所有頁面。
- 訂閱開檔頻道時，目前的進度也一併送出（`Ocr::snapshot`）。
- **匯出 Markdown 時先辨識**（#855，`recognise_for_export`）：勾選「辨識掃描頁的文字」的匯出在自己的背景執行緒中，每頁先問 `OcrPage`，是掃描頁就等它辨識完（每 150 ms `OcrPoll`），設定是手動時也一樣；沒有語言時依設定載入。它 poll 到的結果都交給這個分頁的 `Session`（`Ocr::deliver`），下一步照常送 `ocrPage`、計數，所以不會吃掉 session 自己排的頁。匯出期間這個分頁算是在辨識的文件之一（`Ocr::begin_export`），與各分頁共用 `MAX_ACTIVE`，每頁問 worker 前先等輪到（`export_may_read`）。`STALL` 時間內這份文件沒有任何一頁完成（`ocr_pages_finished`，誰取走的都算），匯出就不再辨識之後的頁（不停止 worker，那是 session 的事）。細節見 [markdown-export.md](markdown-export.md#掃描頁)。

### 命令與事件

見 [ipc-contract.md](ipc-contract.md)：`get_ocr_languages`、`import_ocr_language`、`remove_ocr_language`、`start_ocr`、`stop_ocr`、`set_ocr_focus`，以及開檔頻道的 `ocr`、`ocrPage` 事件。這些命令都只用文件代號與語言代碼，不含路徑；新的 `allow-*` 權限都在 `check-security-config.mjs` 的允許清單裡說明。

### 測試

- `ocr_languages.rs`：列出、自動選擇、讀取、匯入（各種拒絕的原因、數量上限、取代、副檔名大小寫）、移除；內附資料通過檢查。
- `ocr.rs`：以假的文件與 worker 測走訪的順序、佇列滿了、編輯後重新走訪、新 worker、手動與停止、沒有語言、語言資料壞掉、卡住、同時辨識的上限、忙碌的文件與關閉的分頁。
- `documents.rs`（真的 worker）：開啟 `benign/scanned-text.pdf`（語料庫中的掃描樣本，由 `generate.py` 以內建的點陣字型畫出「PRIVACY FIRST」與「SECRET PAPER」，沒有文字層）：辨識後 `get_page_text` 與搜尋都找得到、有文字的文件沒有東西可辨識、設定為手動時等使用者開始。

## 畫面

說明畫面怎麼用上面的命令與事件；使用者看到的行為與文字見 [screen-map.md](../ux/screen-map.md)「掃描頁的文字辨識」。

- **事件**：`ocr`（進度）與 `ocrPage`（某頁辨識好了）走開檔頻道，`useTabs` 認出它們（`isOcrEvent`）交給 `useOcr`，**不當成分頁的變化**（否則會把分頁最後一次告知的文件資訊清掉）。`useOcr` 的狀態（`features/ocr/model.ts`）每個分頁一份：最新的進度，和這份文件的每一頁被辨識了幾次（`versions`）；分頁換了 `DocumentId`（編輯之後）就重新計。
- **文字**：`TextSource.text(doc, page, version)` 的 `version` 變了就重新向主行程要這一頁的文字，所以辨識好的頁面立刻有文字可選取、可標示；`PageSelection` 取得文字時回報這一頁是不是辨識出來的（`recognised`），狀態列據此標示目前這一頁。
- **搜尋**：搜尋做完之後如果又有頁面辨識好，辨識暫停 1 秒就重新搜尋（`useSearch.refresh`）；沒有做完的搜尋、關著的搜尋列都不動。
- **使用者正在看的頁面**：目前頁停留 300 ms 就以 `set_ocr_focus` 告訴主行程（只有顯示中的分頁）。
- **設定**（`OcrSection`）：自動或手動、語言、匯入與移除；匯入由主行程顯示對話框，畫面只聽結果。
- **提示**（`useOcrView`）：辨識結束時狀態列顯示一次結果（完成、停止、沒有語言、失敗）；沒有掃描頁的文件自動辨識完不說話，使用者自己按了「辨識此文件的文字」才說「沒有需要辨識的頁面」。

- **命令與實作**：詳細設計見 [ocr.md](ocr.md)（辨識與另存為可搜尋副本）與 [correct-recognised-text.md](correct-recognised-text.md)（修正已寫入的 `3 Tr` 隱形文字層，B7-12）。

### 端對端測試（`tests/e2e/ocr.spec.ts`）

以真正的 app、`benign/scanned-text.pdf` 與內附的語言資料：自動辨識（狀態列、可搜尋、可選取）、設定為手動時等使用者開始、匯入語言資料（壞的與好的檔案，對話框由 UI Automation 回答）。
