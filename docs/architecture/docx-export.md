# 匯出 Word（.docx）（B3-02、#877、#878）

工作卡 [#233](https://github.com/winner0988/Pdf-reader/issues/233)、[#877](https://github.com/winner0988/Pdf-reader/issues/877)（[ADR 0041](../adr/0041-docx-layout.md) 卡 A）、[#878](https://github.com/winner0988/Pdf-reader/issues/878)（[ADR 0041](../adr/0041-docx-layout.md) 卡 B）；規格 §7「格式匯出」。在匯出對話框（[export.md](export.md)）選「Word 文件（.docx）」，把選的頁面存成一個 `.docx`，提供兩種選項：

- **「保留版面（可編輯）」**（預設，`keep_layout = true`）：在純 Rust 中依 `TextPage`（`PRESERVE_IMAGES | COLLECT_STYLES`）與 `Page::drawings()` 盡力重組 Word 原生結構——段落對齊（靠左、置中、靠右、左右對齊）、縮排、段落間距、水平分隔線、有框線與無框線表格（含框線、底色、跨欄合併與跨列合併）、連續分節的多欄（`<w:cols>`）、跨頁重複的頁首頁尾與頁碼欄位（`header*.xml`／`footer*.xml`、`PAGE`／`NUMPAGES`、`w:pgNumType w:start`），以及混合紙張大小與橫向分節（不含頁首頁尾的節以空白 part 取消沿用）；判斷不確定或超過複雜度上限時，該區段或該頁平滑退回前一層寫法或「只要文字」的一般段落，不失敗、不遺失文字。
- **「只要文字」**（`keep_layout = false`）：只保留頁面上的**文字**（段落，字型家族、大小、粗體、斜體、顏色、底線與刪除線）與**圖片**，依閱讀順序排列，與舊版輸出逐位元組相同。

要與 PDF 像素完全一致請存成 PDF。畫面見 [screen-map.md](../ux/screen-map.md)「匯出」。

## 為什麼自己做，不用 MuPDF 內建的 DOCX 輸出

MuPDF 有自己的 DOCX 寫出器（`docx-output`，會多編譯 `extract` 函式庫），但 Rust 繫結的 `DocumentWriter` 只收「要寫的**檔案路徑**」：worker 依 [ADR 0008](../adr/0008-pdf-worker-isolation.md) 沒有路徑，只拿到一個只能寫入的 handle。要用它只有三條路，都不好：

- 讓 worker 寫到 AppContainer 自己的暫存資料夾再讀回來：worker 開始自己開路徑，與 ADR 0008 的字面衝突（要改 ADR）；
- 直接呼叫 `fz_new_document_writer_with_buffer`（`mupdf-sys`）：C 的例外是 `longjmp`，不能跨過 Rust 的堆疊（見 `owner_password.rs` 的說明）；出錯時整個行程結束，而壞的 PDF 一定會讓它出錯；
- 自己寫一層 C：要改 `mupdf-sys`。

所以 worker 用它本來就要給每個功能用的**結構化文字**（`TextPage`：區塊、行、每個字的字型旗標、大小、顏色）自己組出 `.docx`。純 Rust，沒有新依賴，沒有 `unsafe`，也沒有開 `docx-output`（不增加編譯時間與安裝檔大小）。若將來繫結有了以輸出串流為目標的寫出器，可以換掉，介面（`ExportDocx`）不變。

## 流程

```mermaid
sequenceDiagram
  participant F as 前端（匯出對話框）
  participant M as 主行程
  participant W as 這份文件的 pdf_worker
  F->>M: export_pages { request, doc, pages, format: { kind: "docx", keepLayout } }
  M->>M: 驗證；作者禁止複製時拒絕
  M->>F: （系統的另存對話框，建議「<檔名>.docx」；選到原檔時說明並再問）
  M-->>F: 頻道：Progress { 0, 總頁數 }
  M->>W: ExportDocx { doc, pages, keep_layout, file（只能寫入的 handle） }
  W->>W: 每頁取結構化文字（保留版面時再取 drawings()），組成段落、表格與圖片，打包成 ZIP
  W-->>M: Saved { bytes }
  M->>M: 暫存檔檢查（ZIP 的頭尾與大小）後取代目的檔
  M-->>F: 頻道：Progress { 總頁數, 總頁數 }，然後 true
```

- 與其他格式相同：**前端只說要匯出什麼**，不含路徑；worker 只拿到新暫存檔的只寫 handle（與 `Save`、`SavePages` 相同），主行程檢查寫好的檔案才取代目的檔，失敗時目的檔不變、不留暫存檔（[saving.md](saving.md)）。
- 整份文件一個請求，worker 中途不回報：進度只有開始與結束。按「停止」只在請求送出前有用；worker 做完才寫檔，所以不會留下半個檔案。
- 逾時 5 分鐘（`SAVE_TIMEOUT`）；頁數最多 `LIMITS.maxExportPages`（1,000，與純文字相同）。
- **權限**：作者禁止複製時拒絕（與純文字相同，主行程與命令各檢查一次）；**加密的文件可以匯出**（文件已開啟，內容與純文字一樣能取得；Word 文件本身沒有加密）；有數位簽章的文件可以（這是新檔案）。
- 不能是文件自己的檔案（大小寫不同也算同一個，使用者把檔名打成 `.pdf` 也一樣）：以訊息方塊說明、再問一次。

## 內容

| 項目 | 做法 |
|---|---|
| 段落（只要文字） | MuPDF 的一個文字區塊是一個段落；區塊裡的行以一個空格接起來（中日韓文字之間不加；一行結尾是連字號、下一行以小寫字母開頭時不加空格，連字號留著）；沒有看得見的字的區塊不寫 |
| 段落（保留版面） | `engine/docx/layout.rs` 依字元座標切出文字區段、合併同行與邏輯段落（含首行縮排辨識），寫出對齊（`<w:jc>`：`left`、`center`、`right`、`both`）、左縮排與首行縮排（`<w:ind w:left w:firstLine>`）、段前與段後間距（`<w:spacing>`）；表格外寬度達內容區 40% 以上的獨立水平線附為段落上下框線（`<w:pBdr>`） |
| 表格（保留版面） | **有框線表格**：由 `Page::drawings()` 的線段、矩形、四邊形與細長填色矩形找出相交水平／垂直線的連通分量（單頁可多個表格），依格線寫出 `<w:tbl>`、`<w:tblGrid>`、`<w:tcW>`、`<w:tcBorders>`、儲存格底色（`<w:shd>`）、水平跨欄合併（`<w:gridSpan>`）與垂直合併（`<w:vMerge>`，僅在上下列相同欄起點與跨欄數時合併，文字集中於 `restart` 儲存格）。**無框線表格**：無格線但連續 3 列以上各有 2 欄以上且 `x0` 嚴格對齊、欄區間不重疊時寫出無框線 `<w:tbl>`；對多欄長文設定保守防誤判條件，避免把多欄文章或直書誤判為表格，不確定時一律退回段落 |
| 多欄（保留版面） | `engine/docx/layout.rs` 在表格判斷完成後，針對表格與圖片以外的文字帶依水平空白溝（至少 16 pt）偵測 2～4 欄；全寬段落（標題、摘要、結語）與多欄區段之間以連續分節（`<w:type w:val="continuous"/>`）隔開，並寫出 `<w:cols>` 與欄分隔（`<w:br w:type="column"/>`），依先左欄再右欄的閱讀順序排列。有框線與無框線表格一律優先判定、不會被當成多欄；超過欄數上限（`MAX_COLUMNS = 4`）或欄間無垂直重疊、行數不足時退回卡 A 單欄段落 |
| 頁首頁尾與頁碼（保留版面） | `engine/docx/hf.rs` 以輕量第一階段掃描（僅保留頁頂／頁底區域文字與鄰近分隔線，不解碼圖片、不保留本文，避免多頁匯出記憶體無上限成長）辨識跨頁重複的頁首頁尾，寫入 `word/header*.xml`／`word/footer*.xml` 並從本文移除。**嚴格比對避免掉字或寫錯字**：只有在每一頁文字**完全相同**，或符合明確頁碼格式（英文 `Page N of T`／`Page N`、中文 `第 N 頁，共 T 頁`／`第 N/T 頁`／`第 N 頁`、飾線 `- N -`／`N / T`、純數字）且每一頁的數字皆等於該頁頁碼（允許固定位移如未編號封面）、總頁數於各頁一致且等於來源應有值時才提升；發票號碼、日期、章節號等每頁不同的數字一律留在本文。匯出部分頁面或原始頁碼不從 1 開始時，於該段第一頁的第一個節寫出 `<w:pgNumType w:start="..."/>`（連續分節永不重設頁碼）；若無法組成單一連續遞增頁碼（例如倒序或跳頁匯出），或 Word 的 `NUMPAGES` 會與原始總頁數不同（例如只匯出 10 頁中的 3 頁），那一項留成原字不換成欄位 |
| 每個字的樣子 | 大小（半點）、粗體、斜體、顏色（黑色不寫）、底線、刪除線；相同的連續字合成一個 run |
| 字型 | **不讀字型的名稱**：繫結取名稱的函式遇到不是 UTF-8 的名稱會 panic（模糊測試第一輪就找到）；PDF 的字型多半是以產生它的程式命名的子集，讀者的電腦也沒有。改依 MuPDF 對字型的判斷選 Windows 都有的三個家族：等寬 → Courier New，襯線 → Times New Roman，其他 → Arial；符號字型的私有區字元（項目符號、箭頭）用 Symbol。中日韓文字用文件預設的東亞字型（微軟正黑體） |
| 圖片 | 文字頁面裡的圖片區塊，以 PNG 放進 `word/media/`，依區塊在頁面上的大小（比文字寬時等比縮小到放得進）內嵌在自己的段落；只收灰階與 RGB（CMYK 等略過）、單張不超過 2,500 萬像素、全部最多 2,000 張、64 MB |
| 頁面 | 每頁各自依原始紙張大小與方向分節（跨頁分節標 `<w:type w:val="nextPage"/>`，橫向與旋轉 90°／270° 的頁面標 `w:orient="landscape"`）；只要文字的邊界是短邊的十分之一（最少 0.25 吋，最多 1 吋），保留版面會依頁面內容推估左右與上下邊界並鉗制在合理範圍內；若先前已有節掛載頁首或頁尾，後續不含頁首頁尾（或退回一般段落）的節會掛載空白 `header*.xml`／`footer*.xml`（`rIdBlankHdr`／`rIdBlankFtr`）取消 Word 預設的沿用行為；沒有內容的頁面或表格在節尾時會補一個空段落（節與 OOXML 結構需要它） |
| 字元 | 控制字元、看不見的格式字元、雙向控制字元與零寬字元不寫（與純文字相同的原則）；`& < > "` 跳脫 |

## 版面判斷上限（`engine/docx/layout.rs`、`engine/docx/hf.rs`）

為了防止 CAD 圖面、密布線段、大量分欄或超長文件讓版面分析耗盡時間或記憶體，超過下列任一上限（或座標出現非有限值、`page.drawings()` 失敗）時，**該區段、該頁或跨頁頁首頁尾分析直接退回卡 A 寫法或「只要文字」的一般段落**，不影響其餘頁面，也不會讓匯出失敗或遺失文字：

| 常數 | 上限 | 理由 |
|---|---:|---|
| `MAX_LAYOUT_DRAWING_ITEMS` | 20,000 | 單頁最多掃描的原始繪圖項目數（含曲線）；避免向量地圖或 CAD 檔耗時過久 |
| `MAX_LAYOUT_DRAWING_SEGMENTS` | 4,000 | 單頁最多收集的水平線、垂直線與底色矩形總數；一般複雜財報表約數百條，4,000 兼顧多表與防止線段交點配對膨脹 |
| `MAX_LAYOUT_TEXT_SEGMENTS` | 4,000 | 單頁最多處理的文字區段數；一般頁面約 40～300 段，避免數萬個零散字元拖慢分組與排序 |
| `MAX_TABLE_ROWS` | 200 | 單一表格最多列數；A4／Letter 頁面即使 6 pt 行高也僅約 130 列，200 足夠涵蓋 A3 或超大頁 |
| `MAX_TABLE_COLS` | 32 | 單一表格最多欄數；Word 上限 63 欄、實務報表少見超過 30 欄，防止刻度線或網底被切成極細微欄 |
| `MAX_TABLE_CELLS` | 2,000 | 單一表格最大格數（`列 × 欄`）；限制單一表格產生的 `<w:tc>` 記憶體與 XML 體積 |
| `MAX_TABLES_PER_PAGE` | 16 | 單頁最多表格數（有框線＋無框線）；避免重複方塊裝飾被誤建成大量細碎表格 |
| `MAX_COLUMNS` | 4 | 單一多欄區段最多欄數；報紙、期刊與簡報多為 2～4 欄，超過 4 欄多屬表格、索引或零碎圖說，超過即退回卡 A 單欄段落 |
| `MAX_HF_LINES` | 3 | 單一頁首或頁尾區域最多視覺行數；正常頁首頁尾為 1～3 行，超過 3 行容易誤吞本文，超過即留在本文 |
| `MAX_HF_ANALYSIS_PAGES` | 200 | 跨頁頁首頁尾第一階段掃描最多頁數；將第一階段摘要記憶體與耗時嚴格鎖在常數上界內（每頁僅留頂／底區域最多 24 段文字與鄰近分隔線，不解碼圖片、不留本文），超過 200 頁時略過頁首頁尾提升、退回卡 A |
| `MAX_HF_PARTS` | 16 | 單一 `.docx` 最多寫出的 `word/header*.xml`＋`word/footer*.xml` 檔案數（含取消沿用用的空白 part）；防止 OPC 套件與關聯項目膨脹，超過即退回卡 A |

## 檔案（OPC 套件，ZIP）

`[Content_Types].xml`、`_rels/.rels`、`word/document.xml`、`word/styles.xml`、`word/_rels/document.xml.rels`，有圖片時加 `word/media/imageN.png`，保留版面偵測到跨頁重複頁首頁尾時加 `word/headerN.xml`、`word/footerN.xml`（以及對應的 `[Content_Types].xml` Override 與 `document.xml.rels` 關聯項目；後續無頁首頁尾的節需要取消沿用時，共用空白 `headerK.xml`／`footerK.xml`）。

- **沒有 `docProps`**：沒有作者、建立者、建立與修改時間。ZIP 裡每個檔案的時間是 1980-01-01（格式能說的第一天），所以檔案不會說它是什麼時候、在哪裡做的（隱私的原則，與[隱私匯出](privacy-export.md)一致）。
- **ZIP 只用「儲存」（不壓縮）**：Word 與所有讀取器都接受；沒有解壓縮炸彈要防，也不需要壓縮函式庫。檔案比壓縮的大。
- 大小上限 192 MB（`MAX_DOCX_BYTES`），超過時失敗（`LimitExceeded`），不寫出不完整的檔案。

## 驗證

- **讀回文字核對規則（#878）**：頁首頁尾從本文移至 `word/header*.xml`／`word/footer*.xml`、頁碼換成 `PAGE`／`NUMPAGES` 欄位之後，測試以「**本文的字（MuPDF 第二個讀取器讀回 `.docx`），加上各 `header*.xml`／`footer*.xml` 的靜態文字乘上它實際取代的頁數（同頁連續分節只計 1 頁，並計入 Word 預設沿用規則），再加上另外列出的每個 `PAGE`（依 `<w:pgNumType w:start>` 推算該頁實際值）與 `NUMPAGES`（等於匯出總頁數）取代值，逐字元多重集合等於原 PDF 選取頁面的所有可見字元**」鎖定，確保絕不漏字、不多字、不改壞數字。
- worker（`engine/docx.rs`、`engine/docx/layout.rs`、`engine/docx/hf.rs`、`zip.rs`）：CRC-32 的標準檢查值、ZIP 的目錄與本地標頭一致且讀得回來、時間是 1980、大小上限與檔案數上限；兩種文字都在（中英文）、run 的字型家族、粗體、斜體、顏色、大小；段落與標題與連字號的接法、中文行之間不加空格；`& < > "` 跳脫；每頁一節、依要求的順序、各自的大小與方向；沒有內容的頁面；不合規則的請求（沒有頁面、不存在、重複）；套件的組成與沒有任何作者或日期；圖片是套件中的 PNG、有關聯、大小以 EMU 計；太寬的圖片等比縮小；**字型名稱不是 UTF-8 的 PDF 不會 panic**；**保留版面模式（#877、#878）**：段落對齊（`w:jc` 四種）、左縮排與首行縮排（`w:ind`）、段落間距（`w:spacing`）、水平分隔線（`w:pBdr`）、有框線表格（`w:tbl`、`w:tblGrid`、`w:tcW`、`w:tcBorders`、`w:shd`、`w:gridSpan`、`w:vMerge`）、單頁多表格、無框線表格、雙欄與三欄文章（`<w:cols>`、連續分節 `<w:type w:val="continuous"/>`、`<w:br w:type="column"/>`、先左欄再右欄、不誤判成表格）、有框線／無框線表格不會誤判成多欄、跨頁重複頁首頁尾與英文／中文／飾線頁碼（`header*.xml`、`footer*.xml`、`PAGE`、`NUMPAGES`、OPC `[Content_Types].xml` 與 `document.xml.rels`）、部分連續頁匯出（`w:pgNumType w:start` 與保留原始總頁數不換 `NUMPAGES`）、未編號封面位移＋連續分節不重設頁碼、倒序與跳頁匯出保留原字、非頁碼變動數字（發票號／日期／章節號）與每頁不同頁首頁尾反例不被合併、混合紙張與橫向頁面分節且空白 part 取消沿用、超過 `MAX_COLUMNS`／`MAX_HF_LINES`／`MAX_HF_ANALYSIS_PAGES`／`MAX_HF_PARTS`／表格上限時退回卡 A 或一般段落、「只要文字」不含 `<w:tbl>`／`<w:cols>` 且與舊版逐位元組相同；**MuPDF 自己能把兩種模式寫出的文件讀回來並通過上述讀回文字核對規則**。每個 XML 都以檢查函式確認標籤成對、屬性有引號、`&` 都是實體。
- 真的沙盒（`tests/docx.rs`）：worker 透過只寫 handle 寫出、順序依要求、文件不變；不合規則的請求被拒絕後 worker 還能用；兩種 `keep_layout` 模式對段落、有框線表格、無框線表格、雙欄文章、英文與中文頁首頁尾（含部分匯出）、混合紙張與橫向、以及兩類頁首反例語料樣本的輸出皆通過驗證。
- 主行程（`documents.rs`、`saving.rs`）：含未存的編輯（轉過的頁面是橫向的節）、文件與檔案不變、不能覆蓋自己的檔案、沒有頁面或重複的頁面被拒絕；作者禁止複製時拒絕、加密的文件可以匯出；暫存檔的 ZIP 檢查（頭尾、大小、註解長度）。
- 前端與 E2E：對話框預設送出 `{ kind: "docx", keepLayout: true }`、可切換「只要文字」（`keepLayout: false`）並顯示各自說明，重開對話框回到預設；停止時沒有寫出任何頁面；真的 app 匯出後，用腳本讀 ZIP（CRC 也檢查）、以瀏覽器的 XML 解析器解析每個部分，並驗證有框線表格在保留版面時含 `<w:tbl>`、只要文字時不含 `<w:tbl>`。
- fuzz（`open_document`）：對不可信 PDF 同時執行 `keep_layout = false` 與 `keep_layout = true` 兩條路徑。
- 套件結構另外用 .NET 的 `System.IO.Packaging`（OPC 讀取器）與 `System.Xml` 開過一次，內容類型與關聯都解得開。
- **沒有在 Word 本身開過**：這台電腦的 Word 無法以自動化啟動（要使用者操作），所以 `w:` 標記的細節（子元素順序、必要的屬性）只依規格、MuPDF 的讀取器與上面的檢查。請負責人用 Word 開一份匯出的檔案看看，有問題告訴我。

## 限制

- 目前已實作 ADR 0041 卡 A（段落對齊／縮排／間距／分隔線與有框線／無框線表格）與卡 B（連續分節多欄、跨頁重複頁首頁尾與頁碼欄位、混合紙張與橫向分節）；清單編號、圖文並排與直書重組（#879，卡 C）尚未實作。
- 不支援奇偶頁不同或首頁不同的頁首頁尾（未涵蓋的頁面會明確取消沿用，不誤用上一節的頁首頁尾）。
- 超連結、書籤、表單欄位的值與註解（依現行規則第一版不帶）不在其中。
- 直書的文字目前仍是橫排段落。
- 掃描頁（圖片頁）沒有文字，只有一張圖片；OCR 辨識出的文字（B2-10）不在其中。
- 圖片只有區塊的外框，旋轉或剪裁的圖片以外框的大小放。
