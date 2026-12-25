# 架構決策紀錄（ADR）

每一個「之後要改會很痛」的決定都要寫成 ADR。詞彙定義見根目錄的 [CONTEXT.md](../../CONTEXT.md)。

## 索引

| 編號 | 標題 | 狀態 |
|---|---|---|
| [0001](0001-sandboxed-form-js.md) | 允許沙盒化表單 JavaScript，而非完全禁用 | 已接受 |
| [0002](0002-remote-resource-default-block.md) | 遠端資源預設封鎖，並提供手動信任例外 | 已接受 |
| [0003](0003-mupdf-engine.md) | 選定 MuPDF 作為 PDF 處理引擎 | 已接受 |
| [0004](0004-sensitive-file-scope.md) | 系統層級外洩防護只套用在手動標記的文件 | 已接受 |
| [0005](0005-batch-background-execution.md) | 批次處理可在背景／系統列繼續執行 | 已接受 |
| [0006](0006-password-credential-store.md) | 加密檔案密碼交由系統憑證庫記住 | 已取代（由 ADR 0017 取代） |
| [0007](0007-tech-stack-and-platform.md) | 技術棧與首發平台 | 已接受 |
| [0008](0008-pdf-worker-isolation.md) | PDF 引擎隔離在 pdf_worker 子行程，前端不直接接觸引擎 | 已接受 |
| [0009](0009-default-network-policy.md) | 預設網路政策 | 已接受 |
| [0010](0010-document-id-write-safety.md) | 文件識別碼寫入 PDF 的安全限制 | 已接受 |
| [0011](0011-license-and-distribution.md) | 專案以 AGPL-3.0-or-later 授權並公開原始碼 | 已接受 |
| [0012](0012-tabs-and-worker-per-document.md) | 多份文件以分頁呈現，每份文件一個 worker，單一執行個體 | 已接受 |
| [0013](0013-editing-and-saving.md) | 編輯在文件自己的 worker 中套用，存檔由主行程交出寫入 handle、完整寫好後才取代原檔 | 已接受 |
| [0014](0014-signature-verification.md) | 數位簽章在 worker 中以 Windows CryptoAPI 離線驗證 | 已接受 |
| [0015](0015-ocr.md) | 掃描頁以 MuPDF 內建的 Tesseract 在該文件自己的 worker 中辨識，沙盒不放寬 | 已接受 |
| [0016](0016-redaction.md) | 安全遮蔽是「標記範圍、套用、整份重寫」三步，只對沒有簽章的文件，並在存檔後驗證 | 已接受 |
| [0017](0017-password-memory-key.md) | 加密檔案的密碼記憶以檔案自己的密碼驗證資料為查找鍵，不寫入文件識別碼 | 已接受 |
| [0018](0018-text-boxes-and-fonts.md) | 文字方塊是頁面上的 FreeText 註解，外觀由 worker 以所選字型的子集自己產生 | 已接受 |
| [0019](0019-merge-app-annotations.md) | 合併檔案頁面時以「提取純淨資料、重新建立」攜帶 app 支援的註解 | 已接受 |
| [0020](0020-document-signing.md) | 簽署文件時私鑰只在主行程，以 Windows CryptoAPI 簽署；憑證來自 .pfx 或 Windows 憑證存放區 | 已接受 |
| [0021](0021-form-scripts-in-worker.md) | 表單腳本以 MuPDF 內建的 mujs 在文件自己的 worker 中執行，只跑欄位的按鍵、格式、驗證與計算 | 已接受 |
| [0022](0022-remote-resources-never-loaded.md) | 遠端資源永遠不由 app 載入；使用者確認完整網址後可以交給系統瀏覽器開啟 | 已接受 |
| [0023](0023-sensitive-capture-protection.md) | 開著機敏文件時，主視窗排除在螢幕擷取之外 | 已接受 |
| [0024](0024-batch-operation-admission.md) | 批次處理的操作改為開放清單，依固定的准入規則加入 | 已接受 |
| [0025](0025-attachments-save-only.md) | 附件（內嵌檔案）只列出與另存，永遠不由 app 開啟；另存的檔案標記為來自網際網路 | 已接受 |
| [0026](0026-cross-document-text-index.md) | 跨文件的全文索引：預設關閉，只收開過的檔案，加密存在本機；機敏文件與有密碼的 PDF 不進索引 | 已接受 |
| [0027](0027-offline-local-ai.md) | 離線 AI：使用者自己匯入的模型，在獨立的沙盒行程中執行；第一版只摘要與回答這份文件的問題 | 已接受 |
| [0028](0028-searchable-pdf-text-layer.md) | 可搜尋的 PDF 副本：辨識出的文字以 Tesseract 的空字型寫成隱形的文字層，只用於沒有簽章、沒有加密的文件 | 已接受 |
| [0029](0029-english-interface.md) | 英文介面：預設跟隨 Windows 的顯示語言、可在設定中改；每種語言一份型別相同的字串表，啟動時決定語言 | 已接受 |
| [0030](0030-form-field-editing.md) | 建立與修改表單欄位：在文件自己的 worker 中以型別化的編輯新增、修改、刪除欄位與排 Tab 順序；外觀由 MuPDF 產生；app 不寫任何動作或腳本 | 已接受 |
| [0031](0031-scanning.md) | 從掃描器掃描：主行程以 Windows 的 WIA 2.0 取得影像，驅動程式留在 Windows 的掃描服務裡；影像只在記憶體，由 worker 做成 PDF 的頁面 | 已接受 |
| [0032](0032-merge-many-pdfs.md) | 一次合併多個 PDF：先選存檔的位置，在這次合併專用的 worker 中照插入頁面的規則放入每一份的頁面；目錄是每個來源一個書籤，來源的書籤只帶標題與目標頁 | 已接受 |
| [0033](0033-xfdf-import.md) | 從 XFDF 匯入註解：在這份文件自己的 worker 中以 quick-xml 解析，不接受 DTD 與自訂的實體；只以 app 自己的做法重建支援的註解，整次匯入是一筆可以復原的編輯 | 已接受 |
| [0034](0034-portable.md) | 可攜版（免安裝）：另一個建置，解開的資料夾就能用，裡面附 Fixed Version 的 WebView2；資料都在程式旁邊的 `data\`；支援 64 位元的 Windows 10 22H2 與 Windows 11；正常結束時刪除 worker 的 AppContainer profile | 已接受 |
| [0035](0035-annotation-replies.md) | 註解的回覆：作者名稱只來自設定中自己填的顯示名稱（預設空白），填了才寫進 `/T`，時間一律不寫；刪除註解時整串回覆一起刪除 | 已接受 |
| [0036](0036-edit-existing-text.md) | 編輯頁面上原有的文字：一次改一行，以 fork 的內容過濾移除舊字；新字用原字型、本機同款字型或最接近的本機字型（標示「已替代」）；掃描頁只改編輯的那一處；另有「修正辨識的文字」，只改檔案裡的隱形文字層、畫面不變 | 已接受 |
| [0037](0037-scan-edit-writes-recognised-text.md) | 只有記憶體辨識文字的掃描頁，編輯一行時，同一筆編輯把這一頁辨識出的其他文字寫成隱形文字層；這筆編輯帶著這些字，所以它們會進復原日誌 | 已接受 |
| [0038](0038-redaction-alt-text.md) | 套用遮蔽時，那一頁的替代文字一起拿掉；存檔後的驗證也讀替代文字 | 已接受 |
| [0039](0039-vertical-ocr-text-layer.md) | 直書的辨識行也寫進隱形文字層：沿著直行旋轉的橫書文字，不另做直書字型 | 已接受 |
| [0040](0040-markdown-export.md) | 匯出 Markdown：依閱讀順序寫出標題與段落，掃描頁先以 OCR 辨識；離線 AI 只能調整區塊的順序，不能改字 | 已接受 |
| [0041](0041-docx-layout.md) | 匯出 Word 保留版面：在現有的純 Rust 匯出上重組 Word 原生的表格、多欄、頁首頁尾、清單與圖文並排；不用 MuPDF 的 extract，也不用固定位置的文字方塊 | 已接受 |
| [0042](0042-form-data-exchange.md) | 表單資料的匯出與匯入：只交換 app 列出的欄位的值；匯入沿用 ADR 0033 的嚴格解析與上限，在這份文件的 worker 中解析，整次匯入是一筆可以復原的編輯 | 已接受 |
| [0043](0043-csv-formula-guard.md) | 匯出的 CSV 擋公式：以 `=`、`+`、`-`、`@`、Tab、CR 開頭的儲存格前面加 `'`，匯入時去掉；補充 ADR 0042 | 已接受 |
| [0044](0044-docx-vertical-writing.md) | 匯出 Word 的直書在 Word 裡也是直書：整頁直書寫成直書的節，其他頁面寫成直書的表格格子，算不出放得下時才寫成橫的段落；補充 ADR 0041 | 已接受 |
| [0045](0045-form-script-consent.md) | 表單腳本的詢問改成不擋操作的提示列，可以反悔；有計算欄位的表單，在任何可填的欄位第一次改變內容時就提示；補充 ADR 0021 | 提議中 |

## 規則

- 檔名：`NNNN-英文短名.md`，編號連續、不重複、不重用。
- 內容用繁體中文，至少包含 `## 狀態`、`## 背景`、`## 決定`、`## 後果` 四段；可從 [template.md](template.md) 複製。
- 狀態只能是：**提議中**、**已接受**、**已取代（由 ADR NNNN 取代）**、**已棄用**。
- 已接受的 ADR 不改內容；要推翻就寫一條新的 ADR，並把舊的狀態改成「已取代」。
- **只有專案負責人可以把 ADR 改成「已接受」。** AI agent 只能新增「提議中」的 ADR。
- 新增 ADR 時同步更新上面的索引；CI（`scripts/ci/check-adr.sh`）會檢查編號與索引是否一致。
