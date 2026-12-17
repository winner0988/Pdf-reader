# 匯出 Markdown（#855，ADR 0040 第 1 步）

工作卡 [#855](https://github.com/winner0988/Pdf-reader/issues/855)；決策見 [ADR 0040](../adr/0040-markdown-export.md)；規格 §7「格式匯出」。共用的流程（對話框、暫存檔、進度、停止、頁數上限、禁止複製）見 [export.md](export.md)。

分兩個 PR：第一個是文字層的頁面，第二個是掃描頁（OCR 與「辨識掃描頁的文字」選項，見下方〈掃描頁〉）。範圍依 [#855 的留言](https://github.com/winner0988/Pdf-reader/issues/855#issuecomment-7787360516)：

- 順序就是 MuPDF 讀出的順序，與 Word 匯出相同（不開 `SEGMENT`、`PARAGRAPH_BREAK`、`TABLE_HUNT`、`COLLECT_STRUCTURE`）；掃描頁是 Tesseract 讀出的順序；
- 不做表格；標題只看字級；
- 不顯示 AI 選項（ADR 0040 第 2 步，等 ADR 0027）。

## 流程

```mermaid
sequenceDiagram
  participant F as 前端
  participant M as 主行程
  participant W as 這份文件的 worker
  F->>M: export_pages { request, doc, pages, format: markdown, recognise }
  M->>M: 驗證；作者禁止複製時拒絕
  M->>M: 系統的另存對話框（<原檔名>.md）
  loop 每一頁
    opt recognise，而且還在辨識
      M->>W: OcrPage（掃描頁又還沒辨識過就排進 OCR 佇列）
      M->>W: OcrPoll …（直到這一頁辨識完；取到的結果交給這個分頁的 OCR 工作階段）
    end
    M->>W: GetPageBlocks { doc, page_index }（背景工作，畫面的渲染優先）
    W-->>M: PageBlocks { source, blocks, truncated }（worker host 驗證）
    M-->>F: 頻道：Progress { pagesDone, total }
  end
  M->>M: 寫成 Markdown（markdown.rs），暫存檔再改名，一次寫出
  M-->>F: { scansNotRecognised }
```

- 前端只送格式 `{ kind: "markdown", recognise }`，不經手路徑與內容。
- 停止時在下一頁之前停下（等待辨識時也會停），什麼都不寫（與純文字、Word 相同，所以「已停止」說 0 頁）。
- 寫完回傳沒有辨識出文字的掃描頁數，前端在完成訊息中說出來；使用者關掉系統的對話框時回傳 `null`。

## worker：`GetPageBlocks`

`crates/pdf_worker/src/engine/blocks.rs`。以 `PRESERVE_IMAGES` 取出這一頁的文字頁（與 Word 匯出相同）。回傳的 `source` 說是哪一種頁：

| `source` | 何時 | 區塊 |
|---|---|---|
| `Text` | 頁面有自己的字（包括有隱藏文字層的掃描頁），或沒有字也不是掃描頁 | 下表 |
| `Recognised` | 沒有自己的字，但這份文件在記憶體中有這一頁的 OCR 結果 | OCR 的段落（見〈掃描頁〉），沒有圖片區塊 |
| `Scan` | 沒有自己的字、沒有 OCR 結果，而且是掃描頁（與 OCR 判斷掃描頁的條件相同：`is_scan`） | 沒有，`truncated` 為 false |

`GetPageBlocks` 本身從不辨識任何東西。文字頁的每個區塊回傳：

| 種類 | 內容 |
|---|---|
| `Text` | 外框；文字（每一行的字經過 `copy_text_char`：控制字元變空格、零寬與雙向控制字元拿掉；行與行之間的空格沿用 Word 匯出的 `space_between`，中日韓文字之間不加空格；兩端沒有空格）；有字的行數；大多數字的字級（取到 0.5 點，一樣多時取較大的）與有這個字級的字數；大多數字是不是粗體 |
| `Image` | 外框 |

- 沒有字的文字區塊不回傳；外框的每一邊限制在 ±`MAX_PAGE_SIDE_PT` 內，不是有限數時當成 0。
- 上限：一頁最多 `MAX_PAGE_BLOCKS`（2,000）個區塊，文字合計最多 `MAX_PAGE_TEXT_CHARS`（與取得頁面文字相同）。超過時，超過的那個區塊與之後的都不回傳，`truncated` 為 true。
- 主行程端的驗證（`validate.rs`）：區塊數與字數上限；文字不是空的、兩端沒有空格、不含控制或看不見的格式字元；行數在 1 到字數之間；字級是有限數、大於 0、不超過頁面邊長；有這個字級的字數在 1 到字數之間；外框的每一邊是有限數且在頁面邊長內；`Recognised` 沒有圖片區塊；`Scan` 沒有區塊也沒有截斷。驗證失敗就是協定違規，worker 會被重啟。

## 主行程：寫法

`src-tauri/src/markdown.rs`：

- **內文字級**：所有選取頁面中，字數最多的字級（一樣多時取較小的）。
- **標題**：最多 3 行、200 字的區塊才可能是標題。字級是內文的 1.6 倍以上寫 `#`，1.3 倍以上寫 `##`，1.15 倍以上而且是粗體寫 `###`。
- **項目清單**：以 `•`、`◦`、`▪`、`▫`、`‣`、`●`、`○`、`■`、`□` 開頭，或以 `-`、`·` 加空格開頭的區塊寫成 `- `，不寫原本的符號。編號照原樣當成文字（經過跳脫，看起來一樣）。
- **段落**：其他文字區塊各是一段。區塊之間空一行。
- **圖片**：一行「（圖片）」。
- **頁**：每頁開頭一行 HTML 註解 `<!-- 第 3 頁 -->`，在檢視器中看不到。OCR 辨識的頁寫 `<!-- 第 3 頁：OCR 辨識，可能有誤 -->`。
- **沒有辨識出文字的掃描頁**：寫「（第 3 頁是掃描頁，沒有辨識出文字）」（ADR 0040）。沒有勾選「辨識掃描頁的文字」時，掃描頁一律這樣寫，即使這個分頁的 OCR 已經辨識過它（ADR 的字面：不勾選就不寫辨識的字）。辨識了但段落全部超過上限的掃描頁也這樣寫。
- **沒有文字、也不是掃描頁的頁**（例如只有向量圖形）：寫「（第 3 頁沒有文字層）」，與第一個 PR 相同。
- **被截斷的頁**：在那一頁最後寫「（這一頁的文字太多，其餘沒有匯出。）」。
- **檔案**：UTF-8、沒有 BOM、`\n` 換行、最後一行有換行；沒有前置資料（標題、作者、程式或時間）。
- 程式自己寫的字（「（圖片）」、頁的註解、說明的行）都在字串表（`strings.rs`），依介面語言。

## 掃描頁

### worker：段落從哪裡來

- `ocr.rs` 讀每一行時，以 `TessPageIteratorIsAtBeginningOf` 問這一行是不是 `RIL_BLOCK`（0）或 `RIL_PARA`（1）的開頭，記成 `LineStart`（`Block`、`Paragraph`、`Continues`）。新的 `unsafe` 只有這一個呼叫（`line_start`），在讀行的迴圈內、iterator 還活著的時候。被丟掉的行（例如只有控制字元）把它的開頭交給下一個留下來的行。
- 開頭與行一起存在記憶體中的 OCR 結果（`OcrPages`，與辨識出的字同時建立、同時丟掉）；數量與行數不同時不存，每一行各成一段。
- `recognised_blocks`：每個 `Block` 或 `Paragraph` 開頭開始一個新的文字區塊。區塊的字是各行以 Word 匯出的 `space_between` 接起來，經過 `copy_text_char`；字級是行高（OCR 行外框上下邊的距離）的中位數，取到 0.5 點；粗體一律 false（Tesseract 的 LSTM 不給字型資訊）；外框是各行外框的聯集。上限與文字頁相同。
- 所以標題只能從行高判斷：比內文高 1.6 倍以上的一行字寫成 `#`。

### 主行程：先辨識

`src-tauri/src/export.rs` 的 `write_markdown`、`src-tauri/src/ocr.rs` 的 `recognise_for_export`：

- 勾選時，每一頁在取區塊之前先問這份文件的 worker（`OcrPage`）：不是掃描頁、已經辨識過、辨識失敗就直接取區塊；是掃描頁就排進 OCR 佇列，然後每 150 ms `OcrPoll` 一次，直到這一頁有結果。使用的語言、資料與限制（每頁 120 秒、佇列 4 頁）與 OCR 設定相同；設定是「手動」時也會辨識（使用者勾了選項）。worker 還沒有語言時，依設定選擇並載入一次。
- 等待時在同一個背景執行緒，不佔畫面的渲染；每次 poll 都檢查停止。
- `OcrPoll` 取走的結果都交給這個分頁的 OCR 工作階段（`Ocr::deliver`）：頁面照常收到「這一頁的文字已辨識」，工作階段自己排的頁照常計數，文件的變更次數照常增加（搜尋索引會重建）。
- 沒有安裝語言，或 worker 已經 `STALL`（120 + 90 秒）沒有完成任何一頁時，這次匯出不再辨識之後的頁，那些掃描頁寫「沒有辨識出文字」。
- 問一頁時的錯誤（不是 worker 掛掉）當成那一頁辨識失敗；語言資料被 worker 拒絕當成沒有語言；`OcrPoll` 失敗時不再辨識之後的頁。worker 掛掉（崩潰、逾時、協定違規）時整個匯出失敗，什麼都不寫。
- 停止時，已經排進佇列的頁不會被取消，worker 會在背景讀完，結果留在記憶體中（與這個分頁自己辨識的一樣）。
- 匯出的頁排在佇列的最後（前面最多 4 頁），不是插到最前面。

## 文件的字只會是文字

`markdown::escape` 對文件的每一行：

- 不論在哪裡，`\`、`` ` ``、`*`、`_`、`[`、`]`、`<`、`>`、`&`、`!`、`|`、`~`、`$`（ADR 0040 的清單），加上 `#`（POC 的結論：行中間的 `#` 在 `#` 標題裡會被當成結尾）、`{`、`}`（標題屬性）與 `^`（上標與註腳），前面都加反斜線；
- 在開頭時，`+`、`-`、`=` 與數字後面的 `.`、`)` 也加反斜線。

反斜線放在任何 ASCII 標點前都只顯示那個字，所以多跳脫的字不會改變看到的內容。程式寫的 `#`、`- ` 與註解不經過跳脫，也不含文件的字。

## 測試

- worker（`blocks.rs`）：閱讀順序與行的接法、中文不加空格（`benign/mixed-text-zh-en.pdf`）、Tab 變空格、只有圖形的頁沒有文字區塊、區塊數與字數的截斷、外框的限制；每個結果都以主行程的驗證檢查。
- 協定（`validate.rs`）：每一種不合格的區塊、區塊數與字數上限。
- 主行程（`markdown.rs`）：以 [pulldown-cmark](https://github.com/pulldown-cmark/pulldown-cmark) 0.13.6（`default-features = false`，只在測試中用的 dev-dependency）開啟 GFM、註腳、數學式、標題屬性、上下標、定義清單、wiki 連結，把輸出讀回來：
  - 47 種惡意的字（圖片、連結、自動連結、HTML、註解、程式碼、表格、標題、清單、引言、分隔線、HTML 實體、數學式、行尾反斜線與兩個空格等）在段落、三種標題與清單項目中都只讀回一個文字節點，字與原本相同；
  - 3,000 個隨機字串（由 Markdown 在意的字元、數字、空格與中文組成）在段落與標題中讀回相同；
  - 整個檔案：標題的三個等級、不是粗體就不是第三級、清單、編號留在段落、`-5` 不是清單、圖片、沒有文字的頁、截斷的頁、頁的註解；
  - 太長或太多行的區塊不是標題；內文字級的選法；兩種語言的字串。
  - 拿掉 `^` 或開頭 `+`、`-` 的跳脫時測試會失敗（手動確認過）。
- fuzz：`read_document` 對每份輸入取前兩頁的區塊，並斷言結果通過主行程的驗證；`worker_messages` 的種子加了 `GetPageBlocks` 與 `PageBlocks`。
- 前端（`ExportDialog.test.tsx`）：選 Markdown 時說明保留什麼、解析度停用、送出的格式；停止時說 0 頁；「辨識掃描頁的文字」只在 Markdown 出現、預設勾選、取消勾選後送出 `recognise: false`、完成訊息說幾頁沒有辨識出文字；整份文件都看過而且沒有掃描頁時預設不勾。
- E2E（`tests/e2e/export.spec.ts`）：在真正的 app 中匯出 `benign/mixed-text-zh-en.pdf`，檔案沒有 BOM、沒有 `\r`、以頁的註解開頭，兩個區塊依序是兩種語言的那一行，資料夾中沒有暫存檔。`benign/scanned-text.pdf`（OCR 設定為手動、英文）：勾選時檔案以 OCR 的註解開頭、有兩行字，分頁顯示這一頁已辨識；不勾選時檔案只有掃描頁那一行，完成訊息說 1 頁沒有辨識出文字。

### 掃描頁的測試

- worker（`ocr_worker.rs`、`blocks.rs`）：被丟掉的行把開頭交給下一行；`benign/scanned-text.pdf` 未辨識時是 `Scan`、辨識後是 `Recognised` 而且兩行依序；有隱藏文字層的掃描頁（`benign/scanned-text-layer-jpeg.pdf`）是 `Text`；文字頁不會被當成掃描頁；行接成段落、中文不加空格、字級取行高中位數、外框聯集、沒有開頭資訊時每行一段、截斷。
- ADR 0040 POC 第 5 項：`benign/scanned-two-columns.pdf`（新的語料：一個標題、左右兩欄各兩段，每段 4 行）辨識後依序是標題、左欄兩段、右欄兩段，每段一個區塊，右欄在左欄右邊，標題的字級大於內文 1.3 倍。語料的方塊字有些字母會讀錯（A 讀成 H 等），所以檢查的是結構（段數、行數、字數、每段第一個字），不是拼字。
- 拿掉 `RIL_PARA` 的判斷（只看 `RIL_BLOCK`）時兩欄的測試會失敗；拿掉 OCR 字的跳脫時 `markdown.rs` 的測試會失敗（手動確認過）。
- 協定（`validate.rs`）：`Recognised` 有圖片、`Scan` 有區塊或截斷都是違規；fuzz 種子加了兩種。
- 主行程（`ocr.rs`）：`recognise_for_export` 以假的 worker 測試等待、輪詢、載入語言、沒有語言、語言被拒絕、停止、停滯、一頁的錯誤、poll 失敗與 worker 掛掉；工作階段收到別人取走的結果時告訴頁面並計數，停止的工作階段也會。`markdown.rs`：OCR 頁的註解、掃描頁的說明、沒有文字層的頁，兩種語言。

## 之後

- 1.5.0：依結構樹或分段排順序、表格（[2.0 路線圖](../planning/acrobat-pro-parity.md)）。
- ADR 0040 第 2 步：離線 AI 調整順序（等 ADR 0027）。
