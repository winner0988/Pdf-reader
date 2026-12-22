# App 在這台電腦上保存的資料

工作卡 [#101](https://github.com/winner0988/Pdf-reader/issues/101)（B2-12）。設定頁的「這台電腦上保存的資料」就是這份清單（[screen-map.md](../ux/screen-map.md)「設定」）。

## 位置

全部在 `%LOCALAPPDATA%\io.github.winner0988.pdfreader\`（Tauri 的 `app_local_data_dir`）：

- 本機（Local）而不是漫遊（Roaming）的資料夾，不會隨網域的漫遊設定檔同步到其他電腦；
- 資料夾預設只有目前的 Windows 使用者（與系統管理員）能讀；
- app 不會上傳任何資料。

`PDF_READER_DATA_DIR` 設為絕對路徑時，改用那個資料夾（E2E 測試用來隔離每次執行，見 [e2e.md](e2e.md)）。

| 檔案或資料夾 | 內容 | 誰寫入 | 說明 |
|---|---|---|---|
| `recent.json` | 最近開啟的檔案的**完整路徑**（最多 20 筆）；「不記錄此檔案」的加鹽雜湊值 | 主行程 | [recent-files.md](recent-files.md) |
| `settings.json` | 外觀、介面語言、顯示名稱（選填，預設空白）、是否記錄最近開啟的檔案、掃描頁的文字辨識（自動或手動、語言）、本機全文索引、朗讀語音與速度、上次使用的這台電腦簽署憑證指紋（SHA-256，64 個小寫十六進位字元；選填，只存於主行程） | 主行程 | 本頁「設定」 |
| `sensitive.json` | 在這台電腦上標記為機敏的檔案：文件識別碼與**檔名**（沒有路徑），最多 1,000 筆。標記本身寫在每個檔案裡，這份清單只給設定頁顯示 | 主行程 | [sensitive-files.md](sensitive-files.md) |
| `tessdata\` | 使用者匯入的 OCR 語言資料（`<代碼>.traineddata`，每個最多 64 MiB，最多 20 個）。內附的 `eng`、`chi_tra` 不在這裡，在安裝資料夾的 `tessdata\` | 主行程 | [ocr.md](ocr.md) |
| `fonts\` | 使用者匯入的自訂字型檔（`<雜湊值>.ttf` 或 `.ttc`，每個最多 64 MiB，最多 50 個）與其名稱索引 `metadata.json` | 主行程 | [text-boxes.md](text-boxes.md) |
| `recovery\` | 崩潰復原日誌：有未儲存變更的文件，每份一個，含檔案的**完整路徑**、大小與修改時間，以及還沒存檔的編輯。正常存檔、不儲存或關閉時刪除，只有 app 沒有正常結束時才會留下 | 主行程 | [crash-recovery.md](crash-recovery.md) |
| `index\` | 本機全文索引（預設關閉）：開啟過的文件的文字與檔案的**完整路徑**，以 AES-256-GCM 加密；金鑰以 DPAPI 保護，只有目前的 Windows 使用者解得開。最多 2,000 份、共 256 MiB | 主行程 | [text-index.md](text-index.md) |
| `signatures\` | 重複使用的簽名圖片（`<編號>.sig`，以 DPAPI 加密，每個最多 2 MiB，最多 10 個） | 主行程 | [signature-images.md](signature-images.md) |
| `EBWebView\` | 畫面元件（WebView2）的暫存資料 | WebView2 | 本頁「WebView2」 |

另外，worker 的 AppContainer profile 在 `%LOCALAPPDATA%\Packages\` 底下，解除安裝時由安裝程式刪除（`src-tauri/windows/installer-hooks.nsh`）。

## 讀寫的規則（`src-tauri/src/local_data.rs`）

- **只有主行程**讀寫這些檔案。前端只能透過型別化的命令取得或修改已定義的項目，拿不到路徑，也不能寫入任意內容。
- **寫入**：先寫到旁邊的暫存檔，再改名取代，當機時不會留下半個檔案。
- **讀取**：
  - 有大小上限（`recent.json` 512 KiB、`settings.json` 64 KiB、`sensitive.json` 2 MiB、每個復原日誌 4 MiB；索引的金鑰 4 KiB，目錄與每份文件 32 MiB）；
  - 超過上限、不是 JSON、版本不對或有未知欄位時，當成沒有這個檔案，使用預設值；下次變更時覆寫。

## 設定（`src-tauri/src/settings.rs`）

| 項目 | 預設 | 說明 |
|---|---|---|
| `theme` | `system` | `system`（跟隨系統）、`light`、`dark` |
| `recordRecentFiles` | `true` | 關閉時清除目前的清單，之後開啟的檔案都不記錄；「⋯」選單也不再提供「不記錄此檔案」 |
| `ocrAuto` | `true` | 開啟文件時自動辨識掃描頁的文字；關閉時只在使用者要求時辨識（B2-10） |
| `ocrLanguage` | `null` | 辨識用的語言代碼；`null` 表示 app 決定（繁體中文的資料，也認得英文與數字）。沒有安裝的語言當成 `null` |
| `textIndex` | `false` | 本機全文索引（B3-21，ADR 0026）。`recordRecentFiles` 也開著時才有效；關閉時刪除整個索引 |
| `authorName` | `""` | 註解與回覆的顯示名稱（B5-08，ADR 0035）。預設空白（不寫入作者）；最多 64 字元、單行，不含控制字元與隱藏格式字元，只有空白視同未填。填了之後新加的註解與回覆會由主行程寫入 `/T`（時間一律不寫） |
| `lastSigningCertificate` | `null` | 上次以「這台電腦的憑證」簽署成功後記住的憑證 DER SHA-256 指紋（64 個小寫十六進位字元；B9-04、ADR 0020）。**不送給前端**（只透過 `StoreCertificate.lastUsed` 與 `has_last_signing_certificate` 的布林值反映），只存指紋、不存主旨、簽發者、到期日或密碼；讀入時不是 64 個小寫十六進位字元就當成 `null`，不影響其他設定。憑證檔（`.pfx`／`.p12`）與密碼一律不記；可於設定頁「忘記上次用的憑證」清除 |

- 啟動時就讀取，因為視窗一開始就需要外觀。
- 前端送回**完整的一組設定**（`Settings`，`deny_unknown_fields`；`ocrLanguage` 要像語言代碼，`authorName` 過長度與字元檢查）。`lastSigningCertificate` 不在 `Settings` 內：前端呼叫 `set_settings` 時會保留主行程已記住的指紋，只能透過 `forget_signing_certificate` 清除。有新項目之前寫的檔案沒有 `ocrAuto`、`ocrLanguage`、`textIndex`、`authorName` 或 `lastSigningCertificate`，用預設值。
- 變更立即套用；檔案寫不進去時仍然套用，畫面說明「重新啟動後會回到之前的設定」。
- 所有分頁共用同一組設定（前端的 `SettingsProvider`）。

## WebView2

WebView2 在 `EBWebView\` 保存它自己的資料（快取等）。

- app 不使用 `localStorage`、`IndexedDB` 或 cookie 保存任何東西；
- 頁面只從 app 內建的資源載入（CSP，見 [ipc-contract.md](ipc-contract.md)），不會有網站的資料。

## 刪除

- 設定頁可以清除最近開啟的檔案，以及「不記錄此檔案」的選擇；機敏文件的清單可以逐筆移除（檔案的標記不變，見 [sensitive-files.md](sensitive-files.md)）。清除最近開啟的檔案（或關閉記錄）時，一併刪除目前沒有分頁使用的復原日誌與整個本機全文索引。
- 本機全文索引可以在設定頁單獨清除；先刪金鑰，刪不掉的檔案沒有金鑰也讀不出來（[text-index.md](text-index.md)）。
- 簽名圖片可以在簽名對話框逐個刪除，或在設定頁「全部刪除」清空整個目錄（[signature-images.md](signature-images.md)）；上次記住的簽署憑證指紋可以在設定頁按「忘記上次用的憑證」清除（[signing.md](signing.md)）。
- 關閉 app 後，可以直接刪除整個資料夾：下次啟動時一切回到預設值。
