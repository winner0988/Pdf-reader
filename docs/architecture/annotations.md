# 註解：螢光筆與文字標記、文字附註、手繪線條、印章、幾何圖形與清單側欄（B2-07、B2-08、B4-04、B4-05、B4-06）

工作卡 [#96](https://github.com/winner0988/Pdf-reader/issues/96)（螢光筆與附註）、[#97](https://github.com/winner0988/Pdf-reader/issues/97)（手繪線條與印章）、[#412](https://github.com/winner0988/Pdf-reader/issues/412)（底線、刪除線與波浪線）、[#413](https://github.com/winner0988/Pdf-reader/issues/413)（矩形、橢圓、直線與箭頭）、[#414](https://github.com/winner0988/Pdf-reader/issues/414)（註解清單側欄）；規格 §6「註解標記：螢光筆」。編輯的共通做法（指令、復原、存檔、崩潰復原）見 [ADR 0013](../adr/0013-editing-and-saving.md)、[page-management.md](page-management.md)、[saving.md](saving.md) 與 [crash-recovery.md](crash-recovery.md)；XFDF 匯出與匯入見 [xfdf-export.md](xfdf-export.md) 與 [xfdf-import.md](xfdf-import.md)。

worker 與主行程的做法在前面各節；畫面（選取文字後的「螢光筆」、「底線」、「刪除線」、「波浪線」、放置附註、繪製圖形、選取與變更既有的註解）見「畫面」。

## 註解是標準的 PDF 註解

| app 的動作 | PDF 中的註解 | 說明 |
|---|---|---|
| 螢光筆 | `Highlight`，`/QuadPoints` 是選取的文字的四邊形（每行一個），`/C` 是顏色 | 四種顏色：黃、綠、藍、粉紅 |
| 底線（B4-04） | `Underline`，`/QuadPoints` 是選取的文字的四邊形，`/C` 是顏色 | 四種顏色：黃、綠、藍、粉紅 |
| 刪除線（B4-04） | `StrikeOut`，`/QuadPoints` 是選取的文字的四邊形，`/C` 是顏色 | 四種顏色：黃、綠、藍、粉紅 |
| 波浪線（B4-04） | `Squiggly`，`/QuadPoints` 是選取的文字的四邊形，`/C` 是顏色 | 四種顏色：黃、綠、藍、粉紅 |
| 文字附註 | `Text`（附註圖示，20 × 20 pt），`/Contents` 是附註的文字 | MuPDF 另外加上一個彈出視窗（`Popup`） |
| 手繪線條（B2-08） | `Ink`，`/InkList` 是每一筆的點（PDF 座標），`/C` 是顏色，`/BS` 的 `/W` 是粗細 | 四種顏色（黑、紅、藍、綠）、三種粗細（1、2.5、5 pt）；線條是圓頭圓角，只有一個點的一筆是一個圓點 |
| 標準印章（B2-08） | `Stamp`，`/Name` 是標準名稱（`Approved`、`NotApproved`、`Draft`、`Final`、`Confidential`、`ForComment`、`AsIs`、`TopSecret`），`/C` 是顏色 | MuPDF 產生外觀：英文字、細邊框，略微傾斜，與其他閱讀器的同名印章相同；大小固定 190 : 50 的比例 |
| 填寫與簽署符號（B9-01） | `Stamp`，`/Name` 為 app 自訂名稱（`PdfReaderSymbolCheck`、`PdfReaderSymbolCross`、`PdfReaderSymbolDot`），`/C` 是畫筆顏色 | worker 自行寫出不含字型資源（無 `/Font`）的向量 `/AP /N` 外觀串流：勾號與叉號為圓頭路徑（線寬隨大小縮放），圓點為四段貝茲曲線填滿圓；預設 16 × 16 pt，依 `/Name` 認回 `symbol` |
| 矩形（B4-05、B7-10） | `Square`，`/Rect` 是外框，`/C` 是顏色，`/BS` 的 `/W` 是粗細；雲形邊框帶有 `/BE << /S /C /I 1 >>` | 四種顏色（黑、紅、藍、綠）、三種粗細（1、2.5、5 pt）；選取前與選取後皆可切換雲形邊框 |
| 橢圓（B4-05） | `Circle`，`/Rect` 是外框，`/C` 是顏色，`/BS` 的 `/W` 是粗細 | 四種顏色（黑、紅、藍、綠）、三種粗細（1、2.5、5 pt） |
| 直線與箭頭（B4-05） | `Line`，`/L` 是起點與終點 `[x1 y1 x2 y2]`，`/C` 是顏色，`/BS` 的 `/W` 是粗細；箭頭帶有 `/LE [/None /OpenArrow]` | 四種顏色（黑、紅、藍、綠）、三種粗細（1、2.5、5 pt）；箭頭只在終點帶開放式箭頭 |
| 多邊形與折線（B7-10） | `Polygon`／`PolyLine`，`/Vertices` 是頁面頂點陣列，`/C` 是顏色，`/BS` 的 `/W` 是粗細；`Polygon` 支援 `/BE << /S /C /I 1 >>` 雲形邊框 | 四種顏色（黑、紅、藍、綠）、三種粗細（1、2.5、5 pt）；多邊形至少 3 個頂點，折線至少 2 個頂點，最多 `MAX_SHAPE_VERTICES`（1,000）個、相鄰兩點不可相同 |
| 圖說（B7-10） | `FreeText`，`/IT /FreeTextCallout`，`/CL` 是 4 或 6 個 PDF 座標（起點→〔轉折點→〕錨點），`/LE` 為單一名稱（`/OpenArrow` 或 `/None`），`/Rect` 包含內框與引線＋箭頭，`/RD` 是外框到文字內框的四邊內縮差，`/BS << /W 1.5 >>` | 與文字方塊共用內嵌字型子集與 `PdfReaderTextBox` 私有欄位（`/V 2` 含 `/Callout` 幾何，向後相容 `/V 1`），不呼叫 MuPDF `update()`，由 worker 自行寫出完整 `/AP /N` 外觀（引線、箭頭、方框邊線與內嵌文字）；讀取時若私有 `/Box` 或 `/CL` 與檔案的 `/Rect` 扣掉 `/RD` 或 `/CL` 相差超過 0.5 pt，改以檔案值為準並在下次寫入時更新私有項目（檔案值不合理時視同不認得、不可編輯）；不帶 `PdfReaderTextBox` 的外部 `FreeTextCallout` 維持 `Other` 不可編輯 |

- 每個新註解都有外觀串流（`/AP`，MuPDF 產生），其他閱讀器也看得到。
- **沒填顯示名稱時不寫入任何可識別使用者的資訊（ADR 0035）**：MuPDF 建立註解時不寫作者（`/T`）、建立與修改時間（`/CreationDate`、`/M`）或唯一名稱（`/NM`）；只有使用者在設定中填寫了「顯示名稱」（`Settings.authorName`，預設空白，最多 `MAX_AUTHOR_NAME_CHARS` = 64 字元，主行程驗證與填入）時，app 新加的註解與回覆才會以 `set_author` 寫進 `/T`，時間與 `/NM` 一律不寫。崩潰復原日誌記下當時寫入的名稱，復原、重做與還原時照樣寫入；前端送來的編輯不能帶有作者欄位（主行程拒絕）。隱私匯出與分享前淨化（移除隱藏資料）仍會拿掉所有註解的 `/T`（包括顯示名稱）。
- **回覆（B5-08，ADR 0035）**：`Text` 註解且 `/IRT` 指向同一頁的另一個註解、`/RT` 沒有或為 `/R`。`/RT /Group` 以及 `/IRT` 指向不存在、跨頁或非註解的項目照常當作獨立附註；含 `/State` 或 `/StateModel` 的審閱狀態不顯示於清單與對話框，也不畫在頁面上，但隨父註解一併刪除。回覆的回覆往上追到第一個非回覆註解（防循環，最多 `MAX_REPLY_DEPTH` = 64 層，超過則降級為獨立附註），依頁面 `/Annots` 順序掛在父註解底下。渲染前（`pixmap()` 涵蓋整頁、縮圖、列印、PNG／JPEG 匯出；`render_region()` 涵蓋局部放大）於載入的 `PdfPage` 對該頁所有回覆與審閱狀態呼叫 `set_hidden_for_editing(true)`（僅在記憶體生效，不寫入檔案）。新增回覆寫出 `Text` 註解、`/IRT` 間接參照、與父註解相同 `/Rect`，沒有 `/RT`、`/Popup`（自頁面 `/Annots` 與回覆字典移除 MuPDF 自動建立的 Popup）、`/M`、`/CreationDate`、`/NM`。
- **文字方塊**（[ADR 0018](../adr/0018-text-boxes-and-fonts.md)，尚未實作，實作卡 [#224](https://github.com/winner0988/Pdf-reader/issues/224)–[#228](https://github.com/winner0988/Pdf-reader/issues/228)）是另一種註解：`FreeText`。它的外觀串流由 worker 自己寫（字型的子集），不用上面 MuPDF 產生外觀的做法，也**絕不**對它呼叫 MuPDF 的註解 setter 或 `update()`（會把外觀換成 `/DA` 的字型）。

## 自訂圖片印章：worker 的部分（B2-08）

使用者選的圖片是不受信任的輸入，只在沙盒的 worker 裡解碼；這裡是 worker 這一端，選圖片的對話框與檔案路徑在下一節（主行程），按鈕在畫面的 PR。

- **`PrepareStampImage`**：主行程把使用者選的檔案以**唯讀 handle**交給 worker（worker 拿不到路徑），worker 回 `StampImage`：一個 PNG，裡面**只有像素**。
  - 只收 PNG 與 JPEG（看開頭的位元組；GIF、BMP、TIFF、JPEG 2000 等一律拒絕，少一些解碼器就少一些攻擊面）；檔案最多 16 MiB（`MAX_STAMP_SOURCE_BYTES`），每邊最多 8,192、全部最多 16 Mpx，**在解碼任何像素之前**就檢查（PNG 先讀自己的標頭、MuPDF 再讀一次；JPEG 由 MuPDF 讀標頭）；
  - 殘缺的 PNG（沒有像素資料或結束區塊）拒絕，不當成空白圖片；
  - 解碼成像素之後只留灰階或 RGB（有無透明都可以），縮小到每邊最多 `MAX_STAMP_SIDE_PX`（1,024，每次減半）、再編碼成 PNG；編出來超過 `MAX_STAMP_PNG_BYTES`（1 MiB，雜訊一類壓不下去的圖）就再減半，直到夠小；這個大小也是為了讓崩潰復原的日誌（4 MiB，B2-13）放得下一張圖片加上其他編輯；
  - **不留任何中繼資料**：EXIF（GPS 位置、相機型號、拍攝時間）、PNG 的文字區塊（`tEXt`）、`eXIf`、色彩描述檔等都隨檔案一起丟掉，輸出只有 `IHDR`、`pHYs`、`IDAT`、`IEND`。已知限制：JPEG 的 EXIF 方向不套用（照片會是相機拍的方向，要先轉好再選）。
- **`AddImageStamp { page, rect, png }`**（`WorkerEdit`，主行程用）：`png` 是上面做出來的檔案，worker 再檢查一次（簽名、標頭、大小）、再解碼一次、用像素做成一個新的圖片物件，**不用原來的位元組**（MuPDF 收到 JPEG 檔會原樣放進 PDF，EXIF 也跟著進去；測試的對照組證明這點）。`Stamp` 註解的外觀是一個蓋住單位正方形的表單，畫這張圖，由讀者對應到 `rect`；`/Name` 是 `Picture`（不是標準印章，MuPDF 不會重畫外觀）。
- 測試：`crates/pdf_worker/src/engine/stamp_image.rs`（解碼與重新編碼、EXIF 與 PNG 區塊沒有了、透明保留、存檔的 PDF 沒有任何一個私密字串、對照組：原樣放進去的 JPEG 有；畫出來的像素是圖片的顏色；不是 PNG／JPEG、殘缺、太大、標頭謊稱的大小都拒絕；大圖縮小、雜訊壓到上限內）與 `crates/pdf_worker/tests/stamp_image.rs`（經過真正的沙盒與唯讀 handle，壞圖片拒絕之後 worker 仍可用）。語料：`tests/corpus/images/`（見 [README](../../tests/corpus/README.md)）。

## 自訂圖片印章：主行程的部分（B2-08）

`pick_stamp_image { doc }`（`commands.rs`）：
1. 主行程顯示系統的開啟對話框（`file_dialog.rs` 的 `Kind::OpenImage`：單選，只列 PNG 與 JPEG，不加入 Windows 的最近項目），**路徑留在主行程**，前端只拿到結果；使用者關閉對話框時回 `null`；
2. 在檔案**已開啟**的 handle 上檢查（`open_picture`）：存在、是一般檔案、不超過 `MAX_STAMP_SOURCE_BYTES`（16 MiB）；檢查與讀取是同一個 handle，中間不會被換掉；
3. 交給**這份文件自己的 worker**（`Documents::prepare_stamp_image`；文件的作者不允許註解時拒絕）：worker 只拿到唯讀 handle，做出只有像素的 PNG（見上一節）；主行程再檢查它是 PNG 且大小與 worker 說的相符；
4. 把 PNG 存在這份文件的圖片庫（`pictures.rs`），回傳 `StampImageInfo { image, width, height }`，`image` 是編號，`width` 與 `height` 是畫在頁面上的像素尺寸（大圖已縮小）。

之後前端用 `addImageStamp { page, rect, image }` 把它放到頁面上（一個普通的編輯，可以復原、重做）。

- **圖片庫**：圖片不放在編輯裡（編輯只有編號），由主行程替每份文件保管，**只要編輯歷史（做過的與復原後還可以重做的）有一個編輯用它就留著**：復原會重開文件再套用其餘編輯，每次套用都把圖片連同編輯交給 worker（`WorkerEdit::AddImageStamp { png }`）；worker 掛掉重開檔案時一樣。選了新的圖片時，沒有任何編輯用到的圖片就丟掉（使用者改選另一張）；編號不會再給別的圖片。存檔後歷史清空，圖片也跟著丟掉。最多同時保管 `MAX_PICTURES`（16）張，都有編輯用到時再選會回 `limitExceeded`（請先存檔）；每張最多 1 MiB。
- **崩潰復原**：編輯歷史就是復原日誌（見 [crash-recovery.md](crash-recovery.md)），日誌多了 `pictures`：被已套用的編輯用到的圖片，每張 `{ id, png }`，`png` 是小寫十六進位文字（不另加依賴，大小是兩倍；每張最多 1 MiB，所以一張加上其他編輯一定放得進 4 MiB 的日誌）。放不下時與其他編輯一樣被拒絕，請先存檔。讀日誌時把圖片當不可信任的資料：十六進位必須是 app 自己寫的格式、是 PNG 檔而且標頭的大小是印章可以有的大小、編號不重複、最多 16 張、每個 `addImageStamp` 都找得到它的圖片；`worker` 在套用編輯時還會再檢查並解碼一次。
- 測試（`src-tauri/src/documents.rs`、`pictures.rs`、`recovery.rs`）：圖片變成印章、復原、重做、worker 掛掉後重開都還在、存檔後沒有 EXIF 與相機型號；上一次執行沒存檔的圖片印章在下次開啟時帶著圖片還原，並且能復原與重做；找不到圖片的編輯、不是圖片的檔案、太大的圖片被拒絕，文件還能繼續用；作者不允許註解時拒絕；圖片庫的保留與丟棄規則、上限；日誌的圖片（十六進位、不可信任的內容、大小上限：一張放得下，兩張最大的放不下）；`open_picture` 的各種情形。
- **重複使用的簽名圖片**（B6-02）：除了每次開啟檔案選擇圖片外，使用者可以透過簽名功能保存常用簽名圖片（手繪、文字或匯入），加密保存在這台電腦上，在任何文件點一下即可調用。詳細架構、DPAPI 本機加密存放與 IPC 流程見 [signature-images.md](signature-images.md)。

## 編輯指令

都是 `apply_edit` 的 `Edit`，與頁面編輯相同：主行程先驗證，在文件自己的 worker 中套用，記入編輯歷史（可以復原、重做）與崩潰復原日誌，存檔時才寫入檔案。

| `Edit` | 內容 | 驗證 |
|---|---|---|
| `addHighlight { mark_kind, marks, color }` | 標示文字（螢光筆、底線、刪除線、波浪線）：`mark_kind` 預設為 `Highlight`（相容舊版日誌），`marks` 的每一頁（`{ page, quads }`）各建立一個對應型別的註解。選取的文字跨頁時仍是一個編輯，一次復原全部取消 | 1 到 `LIMITS.maxHighlightPages`（100）頁，頁碼不重複，每頁至少一個四邊形，全部最多 `LIMITS.maxAnnotationQuads`（1,000）個，座標都是有限值且不超過頁面大小的上限；有一頁不符合時，任何一頁都不改變 |
| `addNote { page, at, text }` | 在 `at` 放一個附註 | 文字見下方；作者僅由主行程依 `Settings.authorName` 填入（前端不得提供） |
| `addReply { page, in_reply_to, text }` | 在 `page` 對 `in_reply_to` 新增一則回覆（`Text` + `/IRT`，無 `/RT`、無 `/Popup`、與父註解同 `/Rect`，B5-08、ADR 0035） | 目標須在同一頁且非遮蔽標記／審閱狀態、深度 < `MAX_REPLY_DEPTH`（64）；文字見下方；作者僅由主行程填入 |
| `deleteAnnotation { page, annotation }` | 移除一個註解及其整串同頁回覆（含回覆的回覆與審閱狀態，ADR 0035 選項 3A） | 註解必須在那一頁 |
| `setHighlightColor { page, annotation, color }` | 改變文字標記（螢光筆、底線、刪除線、波浪線）的顏色 | 只能是螢光筆、底線、刪除線或波浪線 |
| `setNoteText { page, annotation, text }` | 改變附註或回覆的文字 | 只能是附註或回覆（非審閱狀態）；回覆限無作者或作者與目前顯示名稱相同（ADR 0035 選項 4A，主行程檢查）；文字見下方；保留原本有無 `/Popup` |
| `addInk { page, strokes, color, width }` | 手繪：`strokes` 的每一筆（頁面空間的點）一起成為一個 `Ink` 註解，所以一次復原取消整張圖 | 至少一筆、每筆至少一個點；最多 `LIMITS.maxInkStrokes`（256）筆、全部最多 `LIMITS.maxInkPoints`（20,000）個點，座標都是有限值且不超過頁面大小的上限 |
| `addShape { page, shape, color, width }` | 在頁面加上幾何圖形（矩形、橢圓、直線、箭頭、多邊形或折線，B4-05、B7-10） | 矩形與橢圓 `rect` 是正的，邊長至少 2 pt；直線與箭頭端點距離至少 2 pt；多邊形 ≥ 3 點、折線 ≥ 2 點、≤ `MAX_SHAPE_VERTICES`（1,000）且相鄰兩點不可相同；雲形邊框僅限矩形與多邊形；座標為有限值且在頁面範圍內；顏色與粗細為合法選項 |
| `setLineEnds { page, annotation, line_ends }` | 移動或調整直線／箭頭的兩個端點（B4-05） | 只能是直線或箭頭；端點距離至少 2 pt；座標為有限值且在頁面範圍內 |
| `setShapeStyle { page, annotation, color, width }` | 改變幾何圖形的顏色或線寬（B4-05） | 只能是矩形、橢圓、直線、箭頭、多邊形或折線；顏色與粗細為合法選項 |
| `setShapeVertices { page, annotation, vertices }` | 調整多邊形或折線的頂點座標（B7-10） | 只能是 app 支援的多邊形（≥ 3 點）或折線（≥ 2 點），頂點數量、頁面邊界與相鄰不重複規則同 `addShape` |
| `setShapeCloudy { page, annotation, cloudy }` | 開啟或關閉矩形與多邊形的雲形邊框（`/BE << /S /C /I 1 >>` 與還原 `/Rect`／`/RD`，B7-10） | 只能是矩形或多邊形；`Circle`、`Line`、`PolyLine` 拒絕 |
| `addStamp { page, rect, stamp }` | 在 `rect` 蓋上標準印章 | `rect` 是正的，每邊至少 `LIMITS.minAnnotationSidePt`（8 pt），座標都是有限值 |
| `addSymbol { page, rect, symbol, color }` | 在 `rect` 放上填寫與簽署符號（`check`、`cross`、`dot`），以 `color`（`InkColor`）繪製無字型向量外觀 | 同 `addStamp`，並檢查 `rect` 碰得到頁面與單頁不超過 `MAX_ANNOTATIONS_PER_PAGE`（2,000） |
| `addImageStamp { page, rect, image }` | 在 `rect` 蓋上使用者自己的圖片印章；`image` 是 `pick_stamp_image` 回的編號（見上一節與下一節） | 同 `addStamp`；圖片必須是這份文件目前有的（主行程找不到時拒絕） |
| `addTextBox { page, rect, model, style, callout? }` | 在 `rect` 放一個文字方塊（FreeText 註解，B2-28，見 [text-box-engine.md](text-box-engine.md)）；`model` 是 `prepare_text_box` 回的號碼（文字與字型已經準備好），`style`：大小、顏色、對齊；選填 `callout`（B7-10）為 2 或 3 點引線與是否帶箭頭 | 同 `addStamp`，大小在 4 到 288 點；文字在準備時驗證（不可全是空白，最多 `LIMITS.maxTextBoxBytes`（4,096 bytes），除了 `\n` 不能有控制字元與看不見的格式字元）；有 `callout` 時引線點數為 2 或 3、相鄰點不同且在頁面內 |
| `setTextBox { page, annotation, model, style, rect? }` | 改文字方塊：換大小、顏色、對齊（`style`），`model` 有的話連文字與字型一起換（`prepare_text_box` 回的號碼），沒有就用方塊原來的文字與字型，**不需要字型**；保留既有的圖說引線（若同時變更 `rect` 則重新吸附錨點） | `style` 同 `addTextBox`；`model` 必須是這份文件準備過的；只能是 app 的文字方塊 |
| `setTextBoxCallout { page, annotation, callout }` | 為 app 的文字方塊加上、調整或移除圖說引線（`callout: null` 還原為一般 `/IT /FreeTextTypeWriter` 文字方塊，移除 `/CL`、`/LE`、`/RD`，B7-10） | 只能是 app 的文字方塊；非 `null` 時驗證 `CalloutLine`（2 或 3 點、座標有限且在頁面內、相鄰點不重複） |
| `setAnnotationRect { page, annotation, rect }` | 移動並縮放手繪、幾何圖形（矩形、橢圓、多邊形與折線採頂點平移）、印章或文字方塊，`rect` 是列出的範圍（見下方）的新位置 | 同上；只能是手繪、矩形、橢圓、多邊形、折線、印章或 app 的文字方塊（多邊形與折線依 `rect` 基準角差值平移所有頂點並檢查頁面邊界） |
| `setPictureAngle { page, annotation, degrees }` | 把使用者自己的圖片印章轉到 `degrees`（從正立起算，順時針為正），以中心為軸；大小不變，範圍變成裝得下轉過的圖片的框（B3-01，見下方） | `degrees` 是有限的數字，絕對值不超過 `MAX_PICTURE_ANGLE_DEGREES`（360，一整圈；`limits.rs`，頁面不需要它：送出的角度一律在 -180 到 180 之間）；只能是使用者自己的圖片印章（`PageAnnotation.picture` 不是 `null`） |
| `flattenAnnotations` | 把頁面上看得到的註解變成頁面內容（B12-01，見下方「平面化註解」） | 沒有參數；已簽署的文件、沒有可以平面化的註解時拒絕；需要作者同時允許修改內容與註解 |

- 座標是頁面空間（PDF 點，頁面左上角為原點，y 向下），與文字選取、搜尋結果的四邊形相同；worker 交給 MuPDF 換算成 PDF 的座標。
- **旋轉圖片印章**（B3-01，`setPictureAngle`）：
  - **認得是哪種印章**：外觀（`/AP /N`）的表單只畫一張圖片，內容不多於 `/I Do`（可以有 `q … cm … Q`）。MuPDF 把印章的圖片叫 `I`，app 自己做的與 MuPDF 重畫過的都是這個形狀；別的軟體做的印章（畫別的東西、或不只一張圖）不認得，也就不能轉，免得蓋掉它的外觀。`PageAnnotation.picture`（`angle`、直立時的 `width` 與 `height`）只有認得的印章才有，頁面以它決定要不要顯示旋轉的控制。
  - **做法**：表單的 `BBox` 是 `[0 0 寬 高]`（點），`Matrix` 是旋轉（PDF 的 y 軸向上，所以頁面上的順時針是負角度），內容是 `q 寬 0 0 高 0 0 cm /I Do Q`；`/Rect` 是轉過的圖片的外框，和 `BBox` 經 `Matrix` 轉過後的外框一樣大，所以閱讀器把它放進 `/Rect` 時不會縮放變形。圖片物件沿用，不複製。全部在 PDF 的空間做，直接改註解字典的 `/AP` 與 `/Rect`（不經 MuPDF 的註解函式，頁面的 `/Rotate` 因此不影響換算）。
  - **轉動的結果**：以中心為軸，大小不變；轉過的外框超出頁面時先移進頁面，還是太大就整張等比縮小到放得進頁面。轉回 0 度就是原來的位置與大小。
  - **MuPDF 的陷阱**：對只含一張圖片的印章呼叫 `update()`，MuPDF 會把外觀重畫成直立、鋪滿 `/Rect` 的樣子（`/I Do`，單位方形），旋轉就沒了。所以轉過的印章被移動或縮放時（`setAnnotationRect`）只改 `/Rect`，不呼叫 `update()`，而且**保持形狀**：要求的框形狀不同時，取放得下的最大的同形狀框，置中。沒有轉過的印章照舊（鋪滿要求的框）。
  - **頁面的 `/Rotate`**：`picture.width`／`height` 是頁面上看到的直立大小（頁面轉四分之一圈時對調）；`angle` 是相對於直立的順時針度數，不受頁面轉向影響。
- **移動與縮放**（`setAnnotationRect`）：印章交給 MuPDF 改 `/Rect`，外觀依印章固有的比例縮放並置中（列出的範圍是縮放後的；轉過的圖片印章不同，見上方）；手繪把每個點重新排進新的範圍：範圍是點的外框加上 MuPDF 在線條四周留的邊（線寬 + 6 pt，讓細線、圓點也點得到），這個邊保持不變，所以只移動時每個點都平移同樣的距離，線條粗細也不變。沒有範圍的軸（水平或垂直的直線）的點放在新範圍的中央；已有超過 `LIMITS.maxInkPoints` 個點的手繪（文件原有的）不移動。
- **附註的文字**：不可以是空的或只有空白，最多 `LIMITS.maxNoteTextBytes`（4,096 bytes，UTF-8）；除了換行（`\n`）不能有控制字元，也不能有雙向控制字元、零寬字元等看不見的格式字元。使用者自己的空白保留。
- **權限**（MVP-19）：`/P` 的第 6 位元（註解）沒有設定時，主行程拒絕所有註解的編輯；頁面編輯仍依第 4、11 位元。以擁有者密碼開啟時全部允許（#88）。
- 頁碼不存在、註解不在那一頁、類型不符時，什麼都不改變。

## 文字方塊的畫面（B2-30）

前端在 `src/features/annotations/`：`TextBoxDialog.tsx`（對話框）、`textBox.ts`（字型家族與變體、顏色、大小的檢查）、`useAnnotations.ts`（開對話框、準備文字、送編輯）、`source.ts` 的 `getFonts`／`prepareTextBox`／`getTextBox`（三個命令的包裝），`tools.ts` 的 `textBoxRectAt`；工具列按鈕在 `Toolbar.tsx`，右鍵項目與工具在 `ReaderShell.tsx`，控制點與鍵盤在 `PageAnnotations.tsx`／`MoveResize.tsx`。畫面與操作見 [screen-map.md](../ux/screen-map.md)。

- 新增：`getFonts` → 對話框 → `prepareTextBox(doc, text, font)`（得到號碼）→ `applyEdit({ kind: "addTextBox", page, rect, model, style })`。
- 改：`getTextBox(doc, page, annotation)` 填入對話框；文字或字型有改才 `prepareTextBox`，然後 `applyEdit({ kind: "setTextBox", page, annotation, model, style })`（沒有改字時 `model` 是 `null`）；只改位置或大小用 `setAnnotationRect`。
- 粗體與斜體不是編輯的欄位：畫面在家族裡找 `bold`／`italic` 符合的那個字型，找不到就說明，不做假的。
- 失敗的原因在對話框裡顯示（錯誤碼對應的訊息），不關對話框；未儲存的變更太多（`limitExceeded`）顯示 pages.saveFirst。
- 對話框（文字方塊與附註的都是）關閉的方式是從畫面上拿掉，沒有 `Dialog.Trigger`，Base UI 不會把焦點還回去。所以 `useAnnotations` 在對話框打開時記下焦點所在的元素（方塊的輪廓、工具列的按鈕、頁面區域），儲存或取消、對話框拿掉之後，焦點回到那裡；那個元素已經不在，或焦點已經在別處時不動（#402）。

## 註解的識別碼

- `AnnotationId` 是註解在文件中的物件編號。
- 編輯歷史重做時（復原、worker 崩潰、崩潰復原）從同一個檔案依序套用同樣的編輯，新註解得到同樣的編號，所以之後的編輯（改顏色、刪除）仍然指向同一個註解。
- 存檔不改變編號：存檔只丟掉沒有用到的物件（`PdfWriteOptions` 的 garbage 等級 1），不會把物件重新編號（等級 2 以上才會）。所以 worker 重新開啟存好的檔案（崩潰後，或存檔後的復原）時，前端已經知道的編號仍然對得上；worker 的測試（`annotation_numbers_stay_the_same_through_saving_and_opening_again`）固定這一點，改成會重新編號的選項它就會失敗。
- 註解被刪除後，它的編號不會再列出；前端也不會用到它。

## 列出頁面的註解（`get_page_annotations`）

- 回傳 `PageAnnotation[]`：`id`、`kind`（`highlight`、`underline`、`strikeOut`、`squiggly`、`note`、`ink`、`stamp`、`symbol`、`textBox`、`rectangle`、`ellipse`、`line`、`arrow`、`polygon`、`polyLine`、`redaction`〔遮蔽標記，B2-19，見 [redaction.md](redaction.md)〕、`other`）、`rect`（顯示的範圍，頁面空間；手繪含線條四周的邊；圖說為內框文字方塊範圍）、`color`（螢光筆是 app 的四種顏色之一時）、`text`（附註或文字方塊的文字）、`picture`（認得的圖片印章才有：`angle`、`width`、`height`，見上方「旋轉圖片印章」；其他是 `null`）、`symbol`（app 的符號註解才有：`check`、`cross`、`dot`）、`symbol_color`（符號顏色，`InkColor`）、`line_ends`（直線與箭頭的起訖端點座標）、`vertices`（多邊形與折線的頁面空間頂點陣列）、`shape_cloudy`（是否為雲形邊框）、`shape_color`（圖形顏色）、`shape_width`（圖形線寬）、`callout`（圖說的引線點陣列與是否帶箭頭，一般文字方塊為 `null`）、`author`（清理後的 `/T`，最多 `MAX_TEXT_BYTES` = 1,024 bytes）、`date`（依 `PdfDate` 解析的 `/M` 或 `/CreationDate`）、`replies`（同頁回覆串 `AnnotationReply[]`，含 `id`、`text`、`author`、`date` 與由主行程計算的 `editable`；回覆與頂層註解合計上限 `MAX_ANNOTATIONS_PER_PAGE` = 2,000）。
- 不列出：連結（見 [links.md](links.md)）、表單欄位、彈出視窗。手繪、幾何圖形與印章（含文件原有的）可以移動與縮放，其他種類（方框等，`other`）只能選取並刪除。
- 文件原有的註解照常由 MuPDF 渲染在頁面上。
- worker 的輸出一律當成不可信任的資料：
  - 附註的文字逐行清理成顯示用的文字（控制字元與連續空白變成一個空白，看不見的格式字元去掉，與目錄標題相同），最多 4,096 bytes；
  - 範圍不是有限值或超過頁面大小上限的註解不列出；
  - 每頁最多 `LIMITS.maxAnnotationsPerPage`（2,000）個；
  - 主行程再以 `validate` 檢查一次，並確認編號不重複、頁碼相符。

## 註解清單側欄（B4-06）

- 側欄的第 5 個分頁「註解」（`AnnotationsListPanel.tsx`）使用 IPC 指令 `get_annotation_summary(doc)` 取得全文件的註解清單（`AnnotationSummary`）。
- 摘要清單中的每個 `AnnotationSummaryItem` 帶有 `id: AnnotationId`，指涉該註解在 PDF 中的物件編號。
- 點擊或使用鍵盤 `Enter` 選取清單中的項目時：
  1. 呼叫 `recordNavigation` 記錄跳轉前的檢視狀態（支援上一頁/下一頁返回）；
  2. 導航至該頁面（`goToPage`）；
  3. 透過 `DocumentView` 的 `chooseAnnotation({ page, id })` 選取該註解，待頁面註解載入完成後將焦點移至該註解的輪廓按鈕，便於直接按 `Delete` 刪除或按 `Tab` 進入工具列；若焦點正在對話框內則不搶焦點。
- 註解清單的更新策略：當側欄「註解」分頁處於作用中時，在文件變更後 debounce 300 ms 重新呼叫 `get_annotation_summary`，並比對目前文件與請求時間捨棄過期的回應。
- 安全性與權限：
  - 作者禁止複製（`/P` 第 5 位元為 0）時，`get_annotation_summary` 仍會回傳摘要供清單顯示，但前端強制停用文字選取（`select-none`）並攔截 `copy` 事件。

## 移除註解不留下內容

- MuPDF 從頁面的 `/Annots` 移除註解、其整串同頁回覆（包含回覆的回覆與審閱狀態，ADR 0035 選項 3A）與各自的彈出視窗；刪除一則回覆時一併刪除回覆它的子回覆；套用遮蔽時 `RedactionSummary.annotations` 計入整串回覆並一併移除；刪除頁面亦移除整頁註解與回覆。
- 其他還指向它們的地方（跨頁的 `/IRT`、彈出視窗的 `/Parent`、結構樹的 `/OBJR`）改成 `null`（`unlink.rs`，與刪除頁面相同，見 [page-management.md](page-management.md)）。
- 完整重寫的存檔就不會再包含它們，例如附註與回覆的文字。

## 平面化註解（B12-01）

`flattenAnnotations`（`crates/pdf_worker/src/engine/flatten_annotations.rs`）把註解照現在的樣子畫進頁面，再把註解移除，之後不能移動、修改或刪除。它是一次編輯，可以復原、重做，也進崩潰復原日誌。

- **畫進頁面的**：附註的圖示、文字方塊、直線、矩形、橢圓、多邊形、折線、螢光筆、底線、波浪線、刪除線、印章、插入記號與手繪。
- **保持原樣的**：連結、表單欄位、遮蔽標記（畫進去就只是圖案，不能再套用，底下的文字卻還在）、附加檔案與影音（畫進去就打不開了）、設成隱藏、不顯示的註解，以及沒有外觀、外觀不是表單（例如直接指到圖片）或大小是零的註解。直接寫在頁面的 `/Annots` 裡、沒有物件編號的註解，判斷方式與其他的相同。
- **一起移除的**：畫進頁面的註解的整串回覆、審閱狀態與彈出視窗（註解的 `/Popup` 指到的，以及只用自己的 `/Parent` 指到註解的）。它們不畫在頁面上；附註的文字也就不在文件裡了，對話框先說明。指向它們的地方改成 `null`（與移除註解相同）。
- **外觀**：檔案裡有 `/AP /N` 就照用（有狀態時照 `/AS`），沒有才由 MuPDF 畫一份（整頁一起畫一次，時間與註解數量成正比）。位置與 MuPDF 顯示時算法相同（`pdf_annot_transform`），包括不隨頁面旋轉（`NoRotate`）與縮放（`NoZoom`）的圖示。
- **頁面內容**：每個外觀是一個 Form XObject，加在頁面自己的資源裡；頁面原本的內容包在 `q … Q` 中，不影響後面畫的；內容自己少寫或多寫了 `Q`、沒有結束標記內容（`BDC` 沒有 `EMC`）時，照數量補齊；停在字串、字典、圖片資料、文字物件或路徑中間時先結束它（`page_overlay::Enclosing`，浮水印與頁首頁尾也用它）。MuPDF 遇到 100 個錯誤就放棄頁面剩下的內容，這時加上去的東西不會畫出來，所以畫進頁面後會確認真的畫得到（`draws_what_was_attached`），畫不到就拒絕，文件不變。幾頁共用內容或資源時，先替這一頁複製，其他頁不變。
- **圖層**：註解有 `/OC` 時，外面多包一層有同一個 `/OC` 的表單，圖層關閉時一樣看不到。
- **掃描頁**：頁面只有圖片時，搜尋與複製用辨識出來的文字（見 [ocr.md](ocr.md)）。文字方塊或印章的字成為頁面內容後，這一頁就有自己的文字，不再用辨識的結果，對話框先說明。
- **列印**：沒有設成要列印（`/F` 的 Print）的註解，成為頁面內容後，列印時也會印出來。
- 不用 MuPDF 的 `bake`：它連遮蔽標記與附加檔案都畫掉、隱藏的註解直接消失、不管圖層，也寫進共用的內容。「分享前淨化」仍用 `bake`，行為不變（見 [sanitize.md](sanitize.md)）。

## 畫面

畫面的行為與文字見 [screen-map.md](../ux/screen-map.md)「註解（B2-07）」。程式在 `src/features/annotations/`。

- **標示螢光筆**：先選取文字（MVP-15），再從右鍵功能表的「螢光筆」選顏色，或按工具列的螢光筆按鈕（用上次的顏色，一開始是黃色）。
  - 選取的文字在每一頁各有一組四邊形（頁面空間，與文字選取、搜尋相同）；`DocumentView` 的 `highlightMarks()` 向文字來源取得，組成一個 `addHighlight`：跨頁也只是一個編輯，一次復原全部取消。
  - 超過 `LIMITS.maxHighlightPages`（100）頁或 `LIMITS.maxAnnotationQuads`（1,000）個四邊形時不送出，狀態列說明請分段標示。
  - 編輯之後文件換了新的編號，選取自然清除，只剩 MuPDF 畫在頁面上的螢光筆。
- **新增附註**：在頁面上按右鍵，選「在這裡新增附註…」；位置是按右鍵的地方（`DocumentView` 的 `pageAt()`，頁面以外的地方不能放），內容在對話框輸入。
- **選取既有的註解**：每個註解在頁面上有一個透明的輪廓按鈕（可用 `Tab` 與螢幕閱讀器操作，標籤是 `annotationLabel`），也可以在註解上點一下。
  - 輪廓讓滑鼠通過：滑鼠點擊是由 `DocumentView` 依位置找出被點的註解（`annotationAt`），所以螢光筆下面的文字仍然可以選取。按下去後移動超過 4 px 是在選取文字，不是點選。
  - 選取的註解旁出現一個小工具列：螢光筆、底線、刪除線與波浪線有顏色與刪除，幾何圖形（矩形、橢圓、直線、箭頭、多邊形、折線）有顏色、線寬、雲形邊框（僅矩形與多邊形）與刪除，附註有文字、編輯與刪除，其他種類只有刪除。`Delete` 刪除，`Esc` 放開。
  - 編輯之後文件換了新的編號，頁面要等新文件的註解清單到了，才知道註解現在在哪裡、還在不在。在那之前，頁面仍畫著上一份的輪廓（那一層的 `data-page-annotations` 加上 `aria-busy`），焦點留在原本的輪廓上；新清單到了，同一個註解（編號是 PDF 的物件編號，編輯後不變）還是同一個按鈕，所以一次編輯之後，下一個按鍵仍然到得了它（#402）。上一份的輪廓不送編輯、不開對話框，控制點與旋轉把手也等新清單才出現。
  - 編輯讓選取的註解不見時（例如刪除或復原），自動放開。焦點原本在這一頁的輪廓或工具列上時，焦點回到頁面區域，和 `Esc` 一樣；焦點已經在別處（例如搜尋框）時不動。
- **畫筆**（B2-08）：工具列的畫筆按鈕開啟後，頁面上多一層 `PageDrawing`（`data-page-drawing`），按住滑鼠、手指或觸控筆拖曳就畫線，放開時送出一個 `addInk`。畫筆維持開啟，可以連續畫多筆；`Esc` 或再按一次按鈕結束（開著選單時，第一次 `Esc` 只關選單）。按鈕旁的選單選顏色（黑、紅、藍、綠）與粗細（細、中、粗），只影響之後畫的線，選擇只記在這次執行中，不寫入設定。
  - 軌跡由 `strokePoints`（`tools.ts`）整理：每個點至少與前一個保留的點相距 1 pt，超過 `LIMITS.maxInkPoints` 就把間距加倍重取，座標四捨五入到 0.01 pt，最後一個點一定保留；按一下沒有拖曳是一個圓點。
  - 這一層是頁面所有層的最上面一層（`DocumentView` 最後才放入），所以工具開著時，連結、表單欄位與文字都不會拿到按下去的事件，也不會選取文字或選取註解；真正的瀏覽器測試（E2E）用內部連結的語料確認：畫過連結是畫線，不會跳頁。
  - 按住時指標被這一層捕捉，移到頁面外也繼續畫；頁面外的點停在頁面的邊上（`keptPointOnPage`），所以手繪不會跑出頁面。
  - 畫的時候以 `<polyline>` 預覽，放開才送出；`pointercancel`（例如觸控被系統接走）放棄這一筆。
- **幾何圖形**（B4-05、B7-10）：工具列的圖形按鈕開啟後，頁面進入繪圖狀態：
  - **矩形、橢圓、直線、箭頭**：按住指標拖曳畫出圖形，放開時送出 `addShape`；按住 `Shift` 時矩形限制為正方形、橢圓限制為正圓形、直線與箭頭鎖定為 45° 的倍數；小於 2 pt 的微小拖曳自動忽略。
  - **多邊形、折線**：點擊逐一加入頂點（`Shift` 將當前線段鎖定為 45° 倍數；移動指標即時顯示預覽線段），連按兩下或按 `Enter` 完成並送出 `addShape`；繪製中按 `Esc` 只放棄尚未送出的頂點並保留工具，工具閒置時按 `Esc` 才退出繪圖模式。
  - 工具列旁下拉選單可切換圖形種類（矩形、橢圓、直線、箭頭、多邊形、折線）、顏色（黑、紅、藍、綠）與線寬（細、中、粗），並在矩形與多邊形下提供「雲形邊框」勾選。
  - 選取矩形或橢圓後，有 8 個控制點可調整大小（`setAnnotationRect`）；選取直線或箭頭後，有起點、終點與中點控制點（`setLineEnds`）；選取多邊形或折線後，顯示頂點控制點與平移輪廓（`PolygonHandles`），可拖曳單一頂點（`setShapeVertices`）或平移整組頂點（`setAnnotationRect`）。
  - 支援鍵盤方向鍵移動（一次 1 pt，加 `Shift` 10 pt）；小工具列支援切換四種顏色、三種線寬、矩形／多邊形的「雲形邊框」（`setShapeCloudy`），或按 `Delete` 刪除。
- **印章**（B2-08）：工具列的印章選單有八種標準印章（已核准、未核准、草稿、最終版、機密、供評論、照現狀、絕密）。選了之後頁面上同樣出現 `PageDrawing`，在頁面上點一下，以點擊處為中心放下（寬 150 pt，`stampRectAt` 保證不超出頁面），放下後工具自動結束。按 `Enter` 放在目前這一頁的中央（給不能使用滑鼠的人；焦點在頁面或印章按鈕時才算，在輸入框、其他按鈕上仍是原本的作用）；`Esc` 取消。
- **自訂圖片印章**（B2-08）：印章選單的最後一項「自訂圖片…」：`AnnotationsApi.pickStampImage(doc)` 呼叫 `pick_stamp_image`（見上方「主行程的部分」），系統的對話框選一個 PNG 或 JPEG，路徑不會到前端。成功時工具變成 `{ kind: "picture", picture }`（`picture` 是 `StampImageInfo`），狀態列說明；之後與標準印章相同：在頁面上點一下放下，或按 `Enter` 放在這一頁的中央，放下後工具結束，`Esc` 取消。放下的是 `addImageStamp`：圖片的形狀（寬高比）不變，**較長的一邊 150 pt**（`pictureRectAt`；太細長的圖，短的一邊至少 `LIMITS.minAnnotationSidePt`，稍微變形但抓得到）。使用者關閉對話框時什麼都不發生；圖片不能用時，狀態列說明原因：太大（`tooLarge`）、未儲存的變更用了太多不同的圖片（`limitExceeded`，請先存檔）、其他（只能用 PNG 或 JPEG）。沒有 `pickStampImage`（展示資料、測試）或作者不允許註解時，這一項停用。
- **旋轉圖片印章**（B3-01）：使用者自己的圖片印章（`picture` 不是 `null`）被選取時，在 `MoveResize` 之外多三樣東西，都送 `setPictureAngle`：
  - 圖片轉過的輪廓（`PictureTurn`，實線多邊形，四個角依角度與頁面的檢視轉向換算）與上方 24 像素的圓點（旋轉把手，`turn.ts` 有幾何）；拖曳把手時輪廓跟著指標，放開才送出；加 `Shift` 每次轉 15 度，否則自由，但接近四分之一圈（2 度內）會靠上去；指標回到中心附近時保持上一個角度；取消不送。
  - 小工具列的「向左轉 15 度」「向右轉 15 度」按鈕；選取時按 `[` 與 `]` 也各轉 15 度（按住不重複）。這是不能用滑鼠的人的做法，把手只給指標。
  - 角度送的是目標角度（`normalizeAngle`：-180 到 180），不是在上一次的角度上再加。作者不允許註解時沒有把手與輪廓，按鈕停用。小工具列在有把手時再高一些，避免蓋住把手。
  測試：`turn.test.ts`（角度與幾何）、`Turn.test.tsx`（按鈕、按鍵、把手、標準印章沒有、作者不允許）。
- **移動與縮放**（B2-08）：選取的手繪與印章多一層 `MoveResize`：拖曳本體移動，拖曳控制點縮放。手繪有八個控制點、自由縮放（線寬不變）；印章只有四個角，維持比例。拖曳時以虛線輪廓預覽，放開才送出一個 `setAnnotationRect`（沒有變動就不送）。也可以用方向鍵移動：一次 1 pt，加 `Shift` 一次 10 pt；按住不放不會連續移動，因為每次按鍵是一個編輯，要等文件接受上一個（新文件的註解清單到了）才能接著做下一個；在那之前按的方向鍵不作用，也不捲動頁面。
- **作者不允許註解**（`/P` 第 6 位元）：工具列的螢光筆、畫筆、印章與右鍵的項目停用（說明是「文件作者不允許變更註解」），右鍵的「新增附註」標示「作者不允許」；註解仍然顯示，也可以選取，但工具列的按鈕都停用，已選取的手繪與印章沒有控制點，`Delete` 與方向鍵不作用。
- **文字的處理**：使用者輸入的附註文字先由 `noteText` 整理成主行程接受的形式：換行統一成 LF、Tab 變成四個空白、控制字元與看不見的格式字元去掉、頭尾空白去掉；空的或超過 `LIMITS.maxNoteTextBytes`（以 UTF-8 計）時對話框說明，不送出。主行程仍會再檢查一次。

## 測試

- 前端（`src/features/annotations/`）：
  - `model.test.ts`：附註文字的整理與長度、找出位置上的註解、名稱（包含幾何圖形種類與顏色）；
  - `source.test.ts`：每頁只問一次、換文件重問、失敗後再問；
  - `Annotations.test.tsx`：右鍵標示並選顏色、工具列按鈕用上次的顏色、作者不允許時不提供、太多時的說明、新增附註（位置與內容）、空的與太長的附註、頁面以外不能放、以鍵盤或點擊選取註解並改顏色與刪除、圖形註解的顏色與線寬切換、改附註（存檔後焦點回到編輯按鈕）、作者不允許時只能看；編輯之後到新清單之前，輪廓與焦點留著而且不送編輯，選取的註解被刪除時焦點回到頁面區域（焦點在別處時不動）。
  - `tools.test.ts`：軌跡的取樣、圖形繪製（矩形、橢圓、直線、箭頭）之 Shift 約束計算（正方形、正圓、45° 直線）、印章的位置不超出頁面、頁面外的點移到邊上、移動與縮放的計算（各控制點、保持比例、最小尺寸）、方框與頁面座標互相換算；
  - `Drawing.test.tsx`（圖片印章）：選圖片後在點擊處放下、形狀與長邊、Enter 放在中央、使用者關閉對話框什麼都不做、三種失敗的說明、沒有 API 時停用；
  - `Drawing.test.tsx`：畫一筆、圖形繪製與 Shift 限制、`Esc` 的作用、放下印章、拖曳移動與縮放、直線把手（起訖端點與中點把手）、方向鍵（1 pt、Shift 10 pt、按住不連續）、沒有權限時沒有控制點。
- E2E（`tests/e2e/annotations.spec.ts`）：選取 Privacy 標示螢光筆，輪廓覆蓋這個字；復原與重做；改顏色；另存新檔，檔案中有標準的 `Highlight` 與 `QuadPoints`、沒有作者與建立時間；重新開啟後仍在，可以刪除。另一個測試新增附註並改內容。第三個測試（B4-05）：繪製矩形與箭頭、修改顏色與線寬、復原與重做、存檔檢查 `/Subtype /Square` 與 `/Subtype /Line`（含 `/LE [/None /OpenArrow]`）、重新開啟後存在並可刪除。
- E2E（`tests/e2e/ink-stamps.spec.ts`）：以滑鼠畫兩筆藍線（頁面上看得到藍色），復原最後一筆；放下「草稿」印章，位置在點擊處、頁面上看得到紅色；用方向鍵與拖曳移動；另存新檔，檔案中有標準的 `Ink`（`InkList`）與 `Stamp`（`/Name /Draft`），沒有作者與時間；重新開啟後仍在，刪除手繪後印章還在。另一個測試只用鍵盤：選了印章按 `Esc` 什麼都不放，再選一次按 `Enter` 放在頁面中央。圖片印章的測試：從含 EXIF 的 JPEG 做印章（形狀、位置、頁面上看得到紅色與藍色的兩半）、復原與重做；app 在沒存檔時結束，日誌裡有圖片（解開十六進位後是 PNG，沒有相機與時間的字串）；重新開啟後還原，印章與圖片都在，還能復原與重做；另存新檔後是標準的 `Stamp` 與圖片物件，檔案中找不到 EXIF 與相機型號。第三個測試：畫筆畫過內部連結時是畫線，不跳頁；收起畫筆後，同一個位置點下去才跳頁。

- worker（`crates/pdf_worker/src/engine.rs`）：
  - 列出註解，不含連結、表單欄位與彈出視窗；
  - 新的螢光筆與附註存檔後仍是標準註解，有 `/QuadPoints` 與外觀，沒有作者、時間與唯一名稱；
  - 改顏色、改文字、類型不符時拒絕；
  - 幾何圖形（B4-05、B7-10）：新增矩形（`Square`）、橢圓（`Circle`）、直線與箭頭（`Line`）、多邊形（`Polygon`）與折線（`PolyLine`），以及矩形／多邊形的雲形邊框（`/BE << /S /C /I 1 >>`）；存檔後包含正確的外觀串流（`/AP`）、顏色（`/C`）、線寬（`/BS /W`）、頂點（`/Vertices`）與箭頭端點（`/LE [/None /OpenArrow]`）；非 app 支援特性（非 `/S /C /I 1` 之 `/BE`、其他型別的 `/BE`、`/IC` 內部填色、`/Measure`、`/IT`、折線 `/LE`）者降級為 `Other`；頁面合併時攜帶圖形與雲形邊框並依 `/RD` 保留矩形內框避免疊加膨脹（`merge.rs`、`tests/shapes.rs`）；
  - 移除附註時一併移除彈出視窗，回覆不再指向它，存檔後檔案中沒有它的文字；
  - 存檔並重新開啟後，註解的編號不變；
  - 一次標示多頁時，有一頁不符就什麼都不改變；
  - 手繪（B2-08）：存檔、重新開啟後是標準的 `Ink`，筆畫的點（PDF 座標）、顏色、粗細都在，有外觀，沒有作者與時間，範圍是點加上線寬與邊；一筆只有一個點是圓點；沒有筆畫、有空的一筆、頁碼不存在時拒絕；
  - 八種標準印章：`/Name` 正確、外觀有對應的英文字、有顏色，沒有作者與時間；
  - 移動與縮放：手繪只移動時每個點平移同樣的距離，縮放時點散布在新範圍（減去不變的邊），線寬不變；印章依固有比例縮放並置中；方框等其他種類、不存在的註解與頁碼拒絕；
  - 負向對照：加上作者、不切斷指向、或存檔時重新編號，對應的測試會失敗。
- 主行程（`src-tauri/src/documents.rs`）：新增、改變、移除、復原後編號不變；不存在的註解、頁碼與不是文字的附註被拒絕；作者不允許註解的文件（RC4 語料，`/P -44`）拒絕註解的編輯（含手繪、圖形、印章與移動）。手繪、圖形與印章的新增、移動、復原、移除與被拒絕的情形（不存在的註解、太小的範圍、頁碼不存在、沒有筆畫）。
- 合約（`crates/ipc_contract`）：註解編輯與 worker 回傳的註解的驗證；圖形座標與線段端點驗證；附註文字的清理；手繪的筆數與點數上限（各自與全部）、座標、印章與移動的範圍（太小、倒置、不是數字），以及前端 JSON 的形式。
