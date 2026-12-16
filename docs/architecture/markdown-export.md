# 匯出 Markdown（#855，ADR 0040 第 1 步）

工作卡 [#855](https://github.com/winner0988/Pdf-reader/issues/855)；決策見 [ADR 0040](../adr/0040-markdown-export.md)；規格 §7「格式匯出」。共用的流程（對話框、暫存檔、進度、停止、頁數上限、禁止複製）見 [export.md](export.md)。

這是第一個 PR：文字層的頁面。範圍依 [#855 的留言](https://github.com/winner0988/Pdf-reader/issues/855#issuecomment-7787360516)：

- 順序就是 MuPDF 讀出的順序，與 Word 匯出相同（不開 `SEGMENT`、`PARAGRAPH_BREAK`、`TABLE_HUNT`、`COLLECT_STRUCTURE`）；
- 不做表格；標題只看字級；
- 掃描頁的 OCR 與「辨識掃描頁的文字」選項是第二個 PR；
- 不顯示 AI 選項（ADR 0040 第 2 步，等 ADR 0027）。

## 流程

```mermaid
sequenceDiagram
  participant F as 前端
  participant M as 主行程
  participant W as 這份文件的 worker
  F->>M: export_pages { request, doc, pages, format: markdown }
  M->>M: 驗證；作者禁止複製時拒絕
  M->>M: 系統的另存對話框（<原檔名>.md）
  loop 每一頁（背景工作，畫面的渲染優先）
    M->>W: GetPageBlocks { doc, page_index }
    W-->>M: PageBlocks { blocks, truncated }（worker host 驗證）
    M-->>F: 頻道：Progress { pagesDone, total }
  end
  M->>M: 寫成 Markdown（markdown.rs），暫存檔再改名，一次寫出
  M-->>F: true
```

- 前端只送格式 `{ kind: "markdown" }`，不經手路徑與內容。
- 停止時在下一頁之前停下，什麼都不寫（與純文字、Word 相同，所以「已停止」說 0 頁）。

## worker：`GetPageBlocks`

`crates/pdf_worker/src/engine/blocks.rs`。以 `PRESERVE_IMAGES` 取出這一頁的文字頁（與 Word 匯出相同），每個區塊回傳：

| 種類 | 內容 |
|---|---|
| `Text` | 外框；文字（每一行的字經過 `copy_text_char`：控制字元變空格、零寬與雙向控制字元拿掉；行與行之間的空格沿用 Word 匯出的 `space_between`，中日韓文字之間不加空格；兩端沒有空格）；有字的行數；大多數字的字級（取到 0.5 點，一樣多時取較大的）與有這個字級的字數；大多數字是不是粗體 |
| `Image` | 外框 |

- 沒有字的文字區塊不回傳；外框的每一邊限制在 ±`MAX_PAGE_SIDE_PT` 內，不是有限數時當成 0。
- 上限：一頁最多 `MAX_PAGE_BLOCKS`（2,000）個區塊，文字合計最多 `MAX_PAGE_TEXT_CHARS`（與取得頁面文字相同）。超過時，超過的那個區塊與之後的都不回傳，`truncated` 為 true。
- 主行程端的驗證（`validate.rs`）：區塊數與字數上限；文字不是空的、兩端沒有空格、不含控制或看不見的格式字元；行數在 1 到字數之間；字級是有限數、大於 0、不超過頁面邊長；有這個字級的字數在 1 到字數之間；外框的每一邊是有限數且在頁面邊長內。驗證失敗就是協定違規，worker 會被重啟。

## 主行程：寫法

`src-tauri/src/markdown.rs`：

- **內文字級**：所有選取頁面中，字數最多的字級（一樣多時取較小的）。
- **標題**：最多 3 行、200 字的區塊才可能是標題。字級是內文的 1.6 倍以上寫 `#`，1.3 倍以上寫 `##`，1.15 倍以上而且是粗體寫 `###`。
- **項目清單**：以 `•`、`◦`、`▪`、`▫`、`‣`、`●`、`○`、`■`、`□` 開頭，或以 `-`、`·` 加空格開頭的區塊寫成 `- `，不寫原本的符號。編號照原樣當成文字（經過跳脫，看起來一樣）。
- **段落**：其他文字區塊各是一段。區塊之間空一行。
- **圖片**：一行「（圖片）」。
- **頁**：每頁開頭一行 HTML 註解 `<!-- 第 3 頁 -->`，在檢視器中看不到。
- **沒有文字的頁**：寫「（第 3 頁沒有文字層）」。ADR 0040 說掃描頁寫「（第 3 頁是掃描頁，沒有辨識出文字）」；這個 PR 還不判斷是不是掃描頁，第二個 PR（OCR）會分開這兩種。
- **被截斷的頁**：在那一頁最後寫「（這一頁的文字太多，其餘沒有匯出。）」。
- **檔案**：UTF-8、沒有 BOM、`\n` 換行、最後一行有換行；沒有前置資料（標題、作者、程式或時間）。
- 程式自己寫的字（「（圖片）」、頁的註解、說明的行）都在字串表（`strings.rs`），依介面語言。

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
- 前端（`ExportDialog.test.tsx`）：選 Markdown 時說明保留什麼、解析度停用、送出的格式；停止時說 0 頁。
- E2E（`tests/e2e/export.spec.ts`）：在真正的 app 中匯出 `benign/mixed-text-zh-en.pdf`，檔案沒有 BOM、沒有 `\r`、以頁的註解開頭，兩個區塊依序是兩種語言的那一行，資料夾中沒有暫存檔。

## 之後

- 第二個 PR：掃描頁的 OCR（`RIL_BLOCK`、`RIL_PARA`）、「辨識掃描頁的文字」選項、OCR 頁的註解。
- 1.5.0：依結構樹或分段排順序、表格（[2.0 路線圖](../planning/acrobat-pro-parity.md)）。
- ADR 0040 第 2 步：離線 AI 調整順序（等 ADR 0027）。
