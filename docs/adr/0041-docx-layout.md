# ADR 0041：匯出 Word 保留版面：在現有的純 Rust 匯出上重組 Word 原生的表格、多欄、頁首頁尾、清單與圖文並排；不用 MuPDF 的 extract，也不用固定位置的文字方塊

## 狀態
已接受

（負責人 2026-12-14 在 Claude Code 的對話中選定 POC〔[#753](https://github.com/winner0988/Pdf-reader/pull/753)〕的做法 B：預設保留版面，對話框保留「只要文字」，分三張卡實作〔[#592 的留言](https://github.com/winner0988/Pdf-reader/issues/592#issuecomment-7702020932)〕。工作卡 B6-07，[#592](https://github.com/winner0988/Pdf-reader/issues/592)，排在 1.3.0。細節照 POC 的建議寫成；這份 ADR 的 PR 由負責人看過再合併。這份修改 [docx-export.md](../architecture/docx-export.md) 的「版面不保留」。）

## 背景
- 現在的「匯出 Word」（B3-02，[docx-export.md](../architecture/docx-export.md)）只保留文字與圖片，依閱讀順序排成段落。欄位、表格、頁首頁尾、清單、圖片的位置都不保留。雙欄的文章常常左右欄的行交錯，表格變成一串文字。
- 這是 Acrobat Pro 的主要功能之一；使用者拿 Word 檔通常是要**改**內容，所以結構（表格、清單、欄）比外觀更重要。
- 現有的匯出刻意不用 MuPDF 內建的 DOCX 輸出（`docx-output`，即 `thirdparty/extract`），原因寫在 docx-export.md。隱私規則：
  - 沒有 `docProps`；
  - ZIP 用 Stored，時間一律 1980-01-01；
  - 不讀 PDF 的字型名稱；
  - 大小上限 192 MB（`MAX_DOCX_BYTES`）。
- POC #753 用 14 個樣本比較三種做法（7 個取自 `tests/corpus/benign/`，7 個合成：雙欄、有框線與沒有框線的表格、頁首頁尾、圖文並排、清單、直書）。

## 選項
| 選項 | 做法 | 結果（POC #753） |
|---|---|---|
| A. MuPDF 的 `extract`（`DocumentWriter`） | 開 `docx-output`，由 MuPDF 寫出 | 寫出 `docProps`（含 `Normal.dotm`、`Microsoft Office Word`）、當下的時間與 deflate；字型名稱沒有跳脫就寫進 `<w:rFonts>`。雙欄交錯；沒有框線的表格被拆成直的段落；`analyse=1` 時圖文並排的圖片不見，還把 PostScript 的除錯輸出印到 `stdout`。繫結只收路徑，`drop` 沒有包 `TRY_CATCH`，要改 fork 才能放進 worker |
| **B. 擴充現有的純 Rust 匯出（負責人選定）** | worker 用 `Page::to_text_page`（`PRESERVE_IMAGES`、`COLLECT_STYLES`）與 `Page::drawings()` 的線與矩形，在 Rust 裡判斷結構，寫出 Word 原生的元素 | 14 個樣本都對：連續分節的雙欄、有框線的表格（底色、合併儲存格）、沒有框線的表格、真的頁首頁尾與頁碼欄位、圖文並排、清單、混合紙張與橫向、直書連貫。沒有新依賴、沒有 `unsafe`、不改 fork；隱私規則全部維持 |
| C. 每塊文字放在固定位置的文字方塊 | 每個區塊一個絕對位置的 `<wp:anchor>`＋`<wps:txbx>` | 看起來最像原檔，但幾乎不能編輯：字型被替換或多打幾個字就被方框切掉或重疊；不能自然換行、調整欄寬或重新分頁；檔案大好幾倍 |

不做也是一個選項：匯出 Word 維持只有文字與圖片。

## 決定（選項 B）

### 範圍
- 匯出對話框選「Word 文件」時多一個選項，兩個值：
  - **「保留版面（可編輯）」**：預設；
  - **「只要文字」**：現在的行為，一字不改。
- 保留版面時，worker 判斷並寫出下列 Word 原生的結構：
  - 段落：對齊（靠左、置中、靠右、左右對齊）、縮排、段落間距、分隔線；
  - 表格：
    - 有框線的表格由 `drawings()` 的線與矩形判斷，寫出 `tblGrid`、`tcW`、框線、底色與合併儲存格（`gridSpan`、`vMerge`）；
    - 沒有框線但多列在同樣位置對齊的文字，寫成沒有框線的表格；
  - 多欄：依水平方向的空白溝分欄，寫成連續分節（`w:sectPr type="continuous"`）＋`w:cols`＋欄的分隔；
  - 頁首頁尾：多頁重複的頂端與底端的行，寫進 `header*.xml`／`footer*.xml`，頁碼換成 `PAGE`／`NUMPAGES` 欄位，從本文拿掉；
  - 清單：項目符號與編號寫進 `word/numbering.xml`，用 `w:numPr`；
  - 圖文並排：圖片旁邊有文字時，用 `wp:anchor`＋`wp:wrapSquare`；
  - 直書：照現在的做法，排成橫的段落、由右到左一行一行。
- **盡力而為**：判斷不出來或不確定的地方，退回現在的段落寫法。判斷失敗不能讓匯出失敗，也不能卡住；字一個不多也不少。

### 不變的規則
- 仍然是**純 Rust**：
  - 不開 `docx-output`，不用 `extract`；
  - 不加依賴，不寫 `unsafe`，不改 fork。
- 不用 `SEGMENT`、`TABLE_HUNT` 這類會把區塊重組成 `Struct` 樹的選項：fork 的繫結讀不到樹裡的行（POC #753 第四節）。如果 ADR 0040 的 POC 證明它們可靠、繫結也補上了，可以另外改用。
- docx-export.md 的隱私規則全部不變：
  - 沒有 `docProps`；
  - Stored ZIP，時間 1980-01-01；
  - 不讀 PDF 的字型名稱，字型家族照現在的對應；
  - 每個 XML 字串都跳脫；
  - `MAX_DOCX_BYTES`、檔案數的上限照舊。
- 新的部分（表格的格數、欄數、清單的層數、頁首頁尾的行數）都有上限，超過就退回段落。數字在第一張卡訂。
- 不用固定位置的文字方塊（選項 C）。
- 介面（`ExportDocx` 請求）只多一個「保留版面」的布林值，worker 依然只拿到只能寫入的 handle。
- 表單欄位的值、註解照現在的規則（第一版不帶）。

### 分三張卡
1. **卡 A：段落與表格**：對齊、縮排、間距、分隔線；有框線與沒有框線的表格；對話框的選項。
2. **卡 B：雙欄與頁首頁尾**：連續分節的多欄；重複的頁首頁尾與頁碼欄位。
3. **卡 C：清單、圖文並排與直書**：`numbering.xml`；`wp:anchor` 的圖文並排；直書的段落重組。

- 每張卡的 PR 都附上 POC 的對應樣本（由腳本產生，放進 `tests/corpus/`）與寫出的結構的測試；第一張卡的 PR 由負責人用 Word 開樣本看過。
- 每張卡都保留現有的檢查：MuPDF 把寫出的檔案讀回來，取出同樣的字（第二個讀取器）；每個 XML 的檢查函式；ZIP 的一致性。

## 後果
- 換來：
  - 匯出的 Word 保留表格、欄、頁首頁尾、清單與圖文並排，而且都是可以直接編輯的 Word 結構；
  - 隱私規則與隔離都不變；
  - 沒有新依賴，也不改 fork。
- 付出：
  - 判斷版面的規則要自己寫與維護，奇怪的版面一定會判斷錯，所以用盡力而為加上退回段落的做法；
  - worker 多一些計算（POC 每份樣本多幾毫秒）；
  - 測試樣本與斷言變多。
- 擋不到的：判斷錯的版面（例如把對齊的兩段文字當成表格）。「只要文字」是退路。
- 之後若要改：換成 MuPDF 的輸出要另寫 ADR，並先解決 A 列的隱私與 `longjmp` 問題；固定位置的文字方塊要另寫 ADR。
- 卡 A 的 PR 一起改：規格 §7「格式匯出」的 Word 補上「保留版面」與「只要文字」，docx-export.md 改寫「版面不保留」。
