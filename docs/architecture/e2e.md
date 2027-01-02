# 端對端測試（E2E）

對應工作卡 QA-02。在 Windows 上啟動**真正的 app**（release 建置，含沙盒中的 `pdf_worker`），從外部操作它的畫面並檢查結果。

## 方案評估

| 方案 | 測什麼 | 需要什麼 | 評估 |
|---|---|---|---|
| **A. Tauri 官方 WebDriver**（`tauri-driver` + Microsoft Edge WebDriver） | 真正的 app | `cargo install tauri-driver`；`msedgedriver.exe` 的版本必須與執行環境的 WebView2 **完全相同**；WebDriver 用戶端（例如 WebdriverIO） | 官方支援，但每次 runner 更新 WebView2 都要下載對應版本的驅動程式，多兩個需要取得與固定版本的工具，CI 容易因版本不符失敗 |
| **B. Playwright 測前端＋模擬 IPC** | 只有 WebView 裡的 UI | Playwright 與瀏覽器 | 快，但測不到主行程、worker、沙盒與 IPC 驗證，也就是本專案最重要的部分；元件層面已經由 Vitest 涵蓋 |
| **C. Playwright 透過 CDP 連上真正的 app**（採用） | 真正的 app | 只有 `@playwright/test`（不下載任何瀏覽器或驅動程式）；WebView2 內建的遠端偵錯 | Microsoft 為 WebView2 app 記載的做法（[Playwright with WebView2](https://learn.microsoft.com/microsoft-edge/webview2/how-to/playwright)）。直接使用 runner 上已有的 WebView2 runtime，沒有版本對應問題 |

採用 **C**。B 不另外做：UI 的細節已經由 Vitest 元件測試負責，E2E 只放「整個 app 串起來」才能驗證的情境。

## 運作方式（`tests/e2e/app.ts`）

每個測試用 `launch(file?, options?)` 啟動一個 app：

1. **環境變數**：WebView2 從環境變數讀取啟動設定。
   - `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=<空閒的埠>`：遠端偵錯只綁 127.0.0.1。
     - WebView2 把這個變數的參數**加在** app 自己的參數之後：app 照常傳入 `src-tauri/tauri.conf.json` 的 `additionalBrowserArgs`（例如讓 WebView2 不自行連網的參數，#121），所以測試的 app 與出貨的 app 相同。
       - 2026-09-30 以 WebView2 154 確認：只設偵錯埠時，瀏覽器行程的命令列仍有 app 的參數。#124 誤以為這個變數會取代 app 的參數，把它們又放進變數一次，已經拿掉。
     - `options.netLog` 另外加上 `--log-net-log`：WebView2 把它發出的每個請求寫進這個檔案（`network.spec.ts`）。
     - `options.browserArguments` 另外加上只用於這次啟動的參數，例如 `network.spec.ts` 的 `--component-updater=fast-update`。
     - `options.deviceScaleFactor` 另外加上 `--force-device-scale-factor`，像 Windows 的顯示比例（例如 150%）一樣縮放，與這台電腦的設定無關。
     - CDP 的模擬（`Emulation.setDeviceMetricsOverride`）做不到：它讓捲軸保持整數的 CSS 像素，重現不了 #83。
     - `options.dataDir` 沿用同一個測試中前一次啟動的資料資料夾（`dataDir(page)`），搭配 `quit(page)`：立即結束前一個 app（像當機一樣，不會在結束時存任何東西），再以同一個資料資料夾重新啟動，用來測試跨次啟動保留的資料（B2-12）。
   - `WEBVIEW2_USER_DATA_FOLDER=<新的暫存資料夾>`：每個測試有自己的 WebView2 瀏覽器行程與設定，不會連到前一個測試留下的行程，也不碰使用者的資料。
   - `PDF_READER_DATA_DIR=<另一個新的暫存資料夾>`：app 自己的資料（最近開啟的檔案，#73）也寫到這裡，不會寫進使用者的清單。這是 app 讀的環境變數（不是 WebView2 的），在 CI 以系統管理員執行時也有效。測試以 `dataDir(page)` 取得這個資料夾。
   - `PDF_READER_SYSTEM_LANGUAGE=<語言代碼>`（例如 `zh-TW`，#683）：取代 Windows 系統語言偵測；值只會對到 `zh-TW` 或 `en`；正式版也會讀取。CI 的 runner 是英文的 Windows，既有的測試用繁體中文的字，透過此變數讓 app 在測試時維持繁體中文介面（亦可設為 `en` 測試英文介面）。程式不限制只在 debug 建置讀取，因為 E2E 用的是正式建置。
2. **開檔**：要開的檔案以命令列參數傳入（與使用者從檔案總管開啟相同的路徑，MVP-06）。只使用 `tests/corpus/` 的檔案。
3. **連線**：等偵錯埠回應後，以 `chromium.connectOverCDP` 連上，取得 app 視窗的頁面。
4. **等 app 的頁面出現**：等到 React 在 `#root` 中畫出東西，最多 60 秒，才把頁面交給測試。
   - 原因（#133）：在每個測試全新的 WebView2 設定中，CI 偶爾要 17～35 秒才載入 app 的頁面——app 的 HTML 那麼晚才到，之後的檔案與呼叫都只要幾毫秒。測試自己的逾時（15 秒）原本就在 app 還沒開始時用完，看起來像各種奇怪的失敗（頁面還是 `about:blank`、找不到空狀態的標題、頁面一直在「繪製中」）。
   - 等待的時間不算在測試的時間限制內：測試的限制加上這次啟動花的時間。
   - 頁面超過 5 秒才出現時，測試的輸出註明花了多久，以及當時的情況，用來確認延遲是在 WebView2／runner，還是 app 自己：
     - app 的視窗是否回應（`IsHungAppWindow`：app 的主執行緒是不是卡住）；
     - app 與它的 WebView2 各個行程用了多少處理器時間；
     - 這台電腦最忙的行程與磁碟。
5. **結束**：中斷連線，以 `taskkill /T` 結束 app 與它的 worker、WebView2 行程，呼叫共用的 `removeTemporaryFolder` 刪除暫存設定（`running.profile`）與資料資料夾（`running.data`）。
   - **暫存資料夾清理與被鎖定時的處理（#484）**：WebView2 行程在結束後，其背景工作或快取機制可能短暫鎖住設定檔內的檔案（例如 `EBWebView\Default\AutofillStrikeDatabase`）。
     - **重試與警告**：`removeTemporaryFolder` 預設重試約 11 秒（`maxRetries: 10, retryDelay: 200`；Node 的 `rmSync` 每次重試會增加一個 `retryDelay`，第 i 次等 i × `retryDelay`，1+2+...+10 次共 11 秒，而非等間隔重試）。若重試後依然因佔用或鎖定失敗（`EBUSY`、`EPERM`、`ENOTEMPTY`），不會丟出例外中斷已完成的測試，而是印出警告（`console.warn`，註明資料夾路徑與錯誤碼），並將該資料夾寫入當次測試輪次的暫存清單檔案（`process.env.PDF_READER_E2E_CLEANUP_MANIFEST`；已無記憶體內 `inMemoryPending` Set，清單僅由檔案維護，確保跨行程一致）。其他非佔用型的檔案系統錯誤則依舊正常丟出。
     - **全域收尾（`globalTeardown`）**：在所有測試執行完畢後，由 Playwright 的 `globalTeardown` 讀取清單重新嘗試刪除這些資料夾；若依然無法刪除則印出警告，不讓整輪測試失敗。清單與暫存狀態僅限當次執行自己建的資料夾（由 `globalSetup` 建立的專屬目錄管理），且該 run 目錄最後由 `globalTeardown` 刪除，`cleanupPendingFolders` 本身不再碰 run 目錄；測試自身（`profile-cleanup.spec.ts`）則使用獨立的暫存清單（`setCleanupManifest`），不干擾整輪測試的清單。絕不使用萬用字元掃描或誤刪同一台機器上其他可能並行執行的 E2E 設定檔。
6. **失敗時**：保存截圖（`screenshot-N.png`）與 app 的日誌（stdout／stderr 與 WebView 主控台，`app-N.log`）到 `tests/e2e/test-results/`，也附在 HTML 報告中。
   - 測試的輸出（也就是 CI 的記錄）另外印出一段摘要，不必下載上傳的檔案就能先判斷（#133）：
     - WebView 在啟動後多久回應、app 的頁面多久出現、app 是否還在執行；頁面慢時的情況（見上一步）；
     - WebView 有哪些頁面、哪一個是測試操作的；
     - 頁面對主行程的呼叫（`invoke`）：各命令已回應幾次、哪些還在等待與等了多久，例如頁面有沒有要求繪製、主行程有沒有回應；
     - 頁面的網址、載入狀態、這份文件何時開始（與 app 啟動的時間比較，看得出頁面是否重新載入）、是否可見與有焦點、視窗大小、畫面上的文字（前 1,000 字）、各頁的繪製狀態，以及有沒有元素以 `aria-hidden`／`inert` 把狀態列或頁面藏起來；
     - 頁面的時間軸（頁面自己的 resource timing，從文件開始起算的毫秒）：app 自己的檔案何時到達、何時解析完與載入完成，以及每個對主行程的呼叫何時送出與回應；
     - 頁面的主執行緒：從測試取得頁面起，計時器或動畫影格停頓超過 0.25 秒的時刻與長度（測試在每份文件中放一個心跳，app 不讀它），以及各類工作花的時間（CDP `Performance`：腳本、版面、樣式、全部工作）；
     - 頁面自己的計時器、動畫影格與對主行程的呼叫（唯讀的 `get_settings`）是否還有回應，以及畫布寬度在十個影格中是否一直改變（符合寬度時，寬度一變就要重新繪製）；
     - 第一頁的頁面元件在 React 中的狀態（從 React 放在元素上的內部欄位讀取，只在失敗時）：是否在等縮放比例穩定（`paused`）、比例、延遲，以及半秒後是否仍是同一個元素（一直重新掛載的元件永遠不會要求繪製）；
     - 測試的定位器看到什麼：狀態列有幾個、頁面文字的前 200 字。
       - 定位器在 Playwright 自己的腳本世界中執行，與頁面的腳本分開。CI 上曾出現頁面文字已顯示文件、定位器卻連狀態列都找不到，頁面也一直沒有畫完的情況（#133），這幾項用來分辨原因；
     - app 日誌的最後 3,000 字。
   - WebView 根本沒有啟動時沒有頁面可截：
     - 在 CI 上改截 runner 的整個桌面，看得到 app 可能在等待的對話框；
     - 在開發者電腦上不截，因為那會截到你自己的螢幕。
   - 日誌另外附上 app 的行程樹與各行程的命令列。
   - WebView 沒有啟動時，錯誤訊息本身就附上 WebView2 瀏覽器行程的命令列：不必下載 CI 上傳的檔案，從記錄就看得出它收到了哪些參數。

app 本身沒有測試專用的建置選項，也沒有開放遠端偵錯。遠端偵錯只在測試程式設定環境變數（或 CI 上的機器原則，見下）時才會開啟。`PDF_READER_DATA_DIR` 與 `PDF_READER_SYSTEM_LANGUAGE` 是正式版也會讀取的一般設定（見 [recent-files.md](recent-files.md) 與 ADR 0029），不是測試專用。能設定 app 環境變數的程式本來就能做更多事，不在威脅模型內。

### CI 上的機器原則

- **原因**：WebView2 Runtime 150 起，**以系統管理員權限（elevated）執行的 app** 會忽略 `WEBVIEW2_*` 環境變數與目前使用者（HKCU）的原則所加的瀏覽器參數，只接受機器原則（HKLM）與 app 本身透過 API 傳入的參數。GitHub 的 Windows runner 以系統管理員執行，所以只設環境變數時，遠端偵錯埠不會開啟。
  - QA-02 初次在 CI 執行時就是這樣：app 正常顯示，但 WebView2 瀏覽器行程的命令列沒有 `--remote-debugging-port`。
  - runner 上是 WebView2 152；本機（一般權限，153）不受影響。
- **做法**：只在 CI（`CI` 環境變數）上，每次啟動 app 前，在 `HKLM\Software\Policies\Microsoft\Edge\WebView2\AdditionalBrowserArguments` 寫入以執行檔名稱（`pdf-reader.exe`）為名的值，app 結束後刪除。
  - 值與環境變數的瀏覽器參數相同：`--remote-debugging-port=<埠>`，需要時再加上 `--force-device-scale-factor`、`--log-net-log` 等。它和環境變數一樣加在 app 自己的參數之後。
  - 值要短。#121 的第一版把 app 的參數也放進這個值，加上 `--log-net-log` 在暫存資料夾的長路徑，約 265 字元；CI 上的 WebView 就沒有帶著偵錯埠啟動（其他測試約 175 字元，都正常）。原因沒有確認，可能是長度上限。現在的值最長約 150 字元。
- **本機**：不會修改登錄檔，因為那是整台電腦的設定；只用環境變數。

### 關於 WebView2 的環境變數

任何能設定 app 環境變數的程式，都能開啟它的 WebView2 遠端偵錯。這是 WebView2 的行為，不是本專案新增的能力。這種程式本身已經以使用者身分在電腦上執行，本來就能讀取使用者能讀的一切，所以這不在威脅模型內（見 ADR 0008 的信任邊界）。

## 目前的測試（`tests/e2e/open.spec.ts`）

| 情境 | 檢查 |
|---|---|
| 啟動 | 空狀態：標題、隱私說明、「開啟」按鈕 |
| 以命令列開啟 `benign/multi-page-10.pdf` | 狀態列顯示檔名與「第 1 / 10 頁」；第 1 頁已由 worker 渲染（`data-state="ready"`）；沒有安全警示橫幅 |
| 開啟 `malformed/page-tree-cycle.pdf` | 錯誤狀態：「這個 PDF 檔案已損毀，無法開啟。」與「開啟其他檔案」 |
| 開啟 `malformed/not-a-pdf.pdf` | 錯誤狀態：「這不是 PDF 檔案。」 |
| 以開啟對話框開啟（#86） | `Ctrl+O` 後取消：沒有分頁；再按「選擇檔案…」，輸入 `benign/single-page.pdf` 並開啟：分頁出現、第 1 頁已渲染。對話框是系統的，由 `answerFileDialog`（`file-dialog.ps1`）以 UI Automation 找到後回答 |
| 匯出（B2-04，`export.spec.ts`） | 純文字寫到另存的檔案；兩頁 PNG 寫到選的資料夾（簽名、72 dpi 的寬度）；取消另存時什麼都不寫 |
| 不自行連網（#121，`network.spec.ts`） | WebView2 瀏覽器行程的命令列帶有 app 的每個參數；啟動、顯示文件並停留到啟動後 25 秒（以 `--component-updater=fast-update` 讓元件更新程式提早到約 10 秒詢問，預設約 60 秒；app 的 `--disable-component-update` 照樣停用它），WebView2 的 net log 除了 app 自己的內容，沒有任何請求 |
| CSP 擋下對外連線（#613，`csp.spec.ts`） | 在頁面中依序嘗試 11 種對外連線（`fetch`、`XMLHttpRequest`、`WebSocket`、`EventSource`、`navigator.sendBeacon`、`<img>`、`<script>`、`<link rel="stylesheet">`、`FontFace`、CSS 的 `url()`、`<iframe>`），確認每一種都被 CSP 擋下並產生 `securitypolicyviolation` 事件（`fetch` 失敗），且 net log 沒有外部位址（`<iframe>` 的三筆預先連線除外，#664） |
| 頁面管理（B2-05，`pages.spec.ts`） | 在縮圖上以右鍵刪除第 3 頁、以「移到…」把第 5 頁移到最前面、右鍵把第 2 頁向右轉；另存後重新開啟：9 頁，搜尋定位各頁、第 3 頁是橫的。另以滑鼠拖曳縮圖移動頁面；`late-repair.pdf` 旋轉並存檔後仍是兩頁、已旋轉；`late-repair-loses-page.pdf` 旋轉時說明檔案內部已損壞，原檔的位元組不變（#958） |
| 表單（B2-09，`forms.spec.ts`） | 填樣本表單的每一種欄位（文字、多行、最大長度、核取方塊、選項按鈕、兩種選單、必填），另存新檔後重新開啟，值都在；唯讀欄位只能看；有腳本的欄位可以填，狀態列說明腳本不執行，沒有對話框；扁平化後另存，頁面上沒有欄位，重新開啟的新檔搜尋得到填的值 |
| 表單單選鈕（#960，`forms.spec.ts`） | 暫緩第一筆編輯，依序點選 Small → Medium → Small，按 Ctrl+S 後放行。確認送出三筆編輯，重新開啟檔案時只有 Small 被選取 |
| 表單的復原（#990，`forms.spec.ts`） | 改選下拉選單並勾選核取方塊，按兩次 Ctrl+Z：每次都顯示文件裡的值，最後沒有要儲存的變更 |
| 輸入到一半捲走頁面（#996，`forms.spec.ts`） | 在 10 頁表單的第 1 頁輸入文字，不離開欄位就捲到最後：分頁標示未儲存；按 Ctrl+S 後捲回來，文字還在，重新開啟檔案也還在 |
| 數位簽章（B2-14，`signatures.spec.ts`） | 開啟 `benign/signed.pdf`：簽章提示列說簽章有效但無法確認簽署者，面板列出語料的測試憑證、簽署時間（標示為簽署者自己聲稱）與離線驗證的說明，關閉後焦點回到按鈕；`signed-docmdp-p1.pdf` 的面板說簽署者不允許任何變更；改動簽章範圍內一個字母的檔案顯示簽章無效、不列簽署者；沒有簽章的文件沒有提示列 |
| 加密並另存新檔（B2-15，`encrypt.spec.ts`） | 在對話框設開啟密碼與權限密碼、限制複製，系統的另存對話框由 UI Automation 回答：原檔的雜湊不變、副本是 AES-256 而且檔案裡沒有密碼；重開副本：要密碼、錯的被拒絕、對的開啟，狀態列說「不可複製」而沒有「不可列印」。簽章與已加密的文件停用這個選單項目並說明原因 |
| 批次處理（B3-04，`batch.spec.ts`） | 系統的選檔（多選）與資料夾對話框都由 UI Automation 回答：三個檔案（一個有密碼）清除中繼資料，有密碼的略過，副本沒有作者，原檔不變，再做一次時名稱加上 (2)；兩個檔案用同一組密碼加密；照片與有簽章的檔案清除 EXIF：照片的副本沒有相機、作者、Photoshop 區塊與縮圖，簽章檔失敗 |
| 從檔案建立 PDF（B3-03，`create-pdf.spec.ts`） | 開始畫面的按鈕開對話框，系統的開啟對話框（多選時在檔名欄打 `"a" "b"`）與另存對話框都由 UI Automation 回答：Word 檔變成 PDF 並在新分頁開啟，檔案夾裡只有這個 PDF，內容沒有作者、標題與 `/Info`；兩張圖片變兩頁，沒有 EXIF；有遠端資源與指令碼的網頁只留下文字；任一個系統對話框關閉時對話框留著、什麼都沒產生；損壞的檔案與謊稱 3.5 GiB 的 Word 檔都以一句話結束，之後 app 照常使用；開著文件時從選單建立，新分頁在旁邊開啟 |
| 從檔案總管建立 PDF（B5-13、B10-03，`create-from-explorer.spec.ts`） | 以 `--create-pdf-from` 再啟動一次，模擬右鍵動詞：三張圖片分三次啟動合成一份；圖片以外的每個副檔名各一個（大小寫混用），從命令列走到新分頁，Office 檔先出現實驗性的說明；不能合在一起、不支援與不存在的檔案只有訊息方塊（`closeMessageBox` 回傳它的標題與內文），不留下檔案。檔案總管的選單本身不在測試範圍 |
| 儲存（B2-02，`saving.spec.ts`） | 還沒有編輯的 UI，所以以 app 自己的 IPC（`apply_edit`，文件 id 取自頁面的 `data-doc`）旋轉第 1 頁：另存新檔後重新開啟新檔，第 1 頁已旋轉、原檔的雜湊值不變；`Ctrl+S` 寫回原檔；`Ctrl+W` 詢問（取消、不儲存）；以 `closeAppWindow`（對 app 視窗送出 `WM_CLOSE`，同關閉按鈕）關閉視窗時詢問，選「儲存」後 app 結束、重新開啟時第 1 頁已旋轉 |
| 無障礙（#192，`accessibility.spec.ts`） | 淺色與深色各一次，以 axe-core 檢查真正的 app（含色彩對比，jsdom 量不了）：空的視窗與「⋯」選單、有目錄的文件（目錄、縮圖、搜尋列）、有主動內容的文件（橫幅與詳細資料）、有表單的文件與要密碼的文件、設定、快捷鍵、關於、匯出與隱私匯出的對話框、文字方塊的對話框與選取方塊時的小工具列。axe-core 由測試以 CDP 的 `Runtime.evaluate` 放進頁面（不受 CSP 限制），app 本身不帶它；結構的檢查見 `src/features/shell/Accessibility*.test.tsx`（#187） |
| 搜尋列與橫幅（#281，`search-bar.spec.ts`） | 開啟 `malicious/openaction-js.pdf`（警示橫幅）與 `benign/signed.pdf`（簽章提示列），按 `Ctrl+F`：搜尋列在畫布的範圍內，橫幅的每個按鈕都沒有被它蓋住；按「詳細資訊」開明細面板，面板的按鈕也沒有被蓋住、搜尋列留在面板的左邊；關閉面板、關閉橫幅都按得到。畫面上的位置只有真正的 WebView 量得到（jsdom 不排版） |
| 文字方塊（B2-31，`text-box.spec.ts`） | 用這台電腦真正的 Windows 字型：英文、繁體中文、簡體中文、日文各放一個方塊，頁面上看得到字、搜尋找得到、拖曳選取後複製得到、另存後只多了子集的大小、重新開啟後都還在；以鍵盤放置、移動、縮放、改字與換字型、刪除、復原與重做，焦點一直在方塊上（刪除後回到頁面區域）；沒存檔就結束後還原（日誌裡是子集不是字型）；缺字、可變字型與彩色字型被拒絕而且對話框不關。**只在 CI 上做**（要登錄一個使用者自己的字型，`E2E_REGISTER_FONT=1` 才在本機做，結束一定移除）：字型在對話框開著時消失、文件在沒有這個字型的電腦上開啟、受限授權、輪廓不是 TrueType、只准檢視與列印。字型的選擇與缺字時的處理見 [text-boxes.md](text-boxes.md) |
| 簽署文件（B3-06，signing.spec.ts） | 有未儲存變更（以 pply_edit 旋轉第 1 頁）的文件，對話框說明原因、沒有簽署按鈕；已加密的文件停用選單項目並標示。**只在 CI 上做**（要讓 Windows 載入測試憑證，E2E_SIGNING=1 才在本機做）：以 PowerShell 把 certificates/signer.pfx 放進目前使用者的「個人」存放區，選這張憑證、不用密碼簽署，副本在新分頁開啟、簽章有效，結束時連同私鑰移除；系統的開啟與另存對話框由 UI Automation 回答，用 certificates/signer.pfx 檔案簽署，副本在新分頁開啟、簽章提示列說簽章有效但無法確認簽署者、面板列出測試憑證；原檔的雜湊不變、副本以原檔的位元組開頭、檔案與頁面裡都沒有密碼。密碼不對只說密碼不對或不是憑證、沒有寫出檔案；過期的憑證說明已經過期。文件裡有空白簽章欄位時（#902，`benign/signature-field-unsigned.pdf`），對話框預選 `ApplicantSig`，簽好的副本在新分頁開啟、面板列出這個欄位。勾選「認證文件」（#903）時，副本的面板列出認證與允許的變更，再開簽署對話框時不能再認證並說明原因；簽在 `benign/signature-fields-two-pages.pdf` 的第一個空白欄位也能認證，另一個欄位仍可選。做法見 [signing.md](signing.md) |
| 在所有文件中搜尋（B3-21，	ext-index.spec.ts） | 本機全文索引一開始是關的，開檔不留下任何東西；在設定開啟後，開著的與再開的兩份文件（同樣的字）都收進索引，索引資料夾的每個檔案裡都沒有它們的字、檔名與資料夾名稱（UTF-8 與 UTF-16 都查）；兩份都關閉後，從開始畫面的按鈕搜尋找到兩份、頁面上沒有路徑，按其中一份的「第 7 頁」在新分頁開啟並跳到第 7 頁；把它標記為機敏後，Ctrl+Shift+F 再搜尋只找到另一份；在設定清除後索引資料夾不在了 |
| 拒絕未授權的命令（#425，`refused-commands.spec.ts`） | 執行中的 app 拒絕未授權的 Tauri 內建命令（`plugin:event|listen`、`plugin:window|set_title`、`plugin:path|resolve_directory`、`plugin:app|version`、`plugin:webview|create_webview_window`）與不存在的命令（`read_file`）；對照組（`get_settings`）可正常呼叫 |
| 鍵盤完整操作與焦點還原（B4-09，#417，`keyboard-walkthrough.spec.ts`） | 每個畫面與對話框只用鍵盤操作一遍：全域快捷鍵（`Ctrl+/`、`Ctrl+P`、`Ctrl+Shift+F`、`Ctrl+F`）、選單中的所有對話框、外部與封鎖連結確認、文字方塊與註解（驗證 #402 焦點還原至註解）、大綱書籤刪除與重新命名、遮蔽個資與確認、縮圖移動頁面、附件危險提醒、表單扁平化、未儲存變更詢問、警示與簽章明細面板。驗證焦點初值、Tab 鍵陷阱（trap，對話框內依控制項數量輪詢多輪 Tab 與 Shift+Tab 確認焦點不逸出對話框且至少移動一次）、Esc 關閉、關閉後焦點精確還原至觸發元件（絕不掉到 `body`），以及 axe-core 在淺色與深色主題下無 serious 以上的無障礙問題 |

之後每張功能卡都可以在 `tests/e2e/` 加上自己的驗收情境。預期文字一律從 `src/i18n/zh-TW.ts` 取得，不要寫死。

### 未自動化或無法以 E2E 模擬的情境：作業系統檔案拖放（#436）

Windows 上的檔案拖放開檔（MVP-R1）由 Tauri 與 WebView2 在原生視窗層處理：
- **原生層事件機制**：Tauri 依據視窗設定（`tauri.conf.json` 中 `dragDropEnabled` 預設為 `true`），在 Win32 視窗（HWND）層級向作業系統註冊 OLE `IDropTarget`。當使用者從 Windows 檔案總管拖曳檔案至視窗放下時，作業系統透過 OLE COM 介面傳送 `STGMEDIUM` / `HDROP` 檔案路徑，Tauri 原生事件迴圈接收後觸發 `WindowEvent::DragDrop`，由 `commands::on_window_event` 交給 `commands::open_paths`。
- **Playwright CDP 的限制**：本專案採用方案 C，由 Playwright 透過 Chrome DevTools Protocol（CDP）連線至 WebView2 網頁。網頁 DOM 層級的 `dispatchEvent`、`DataTransfer` 模擬或 CDP 的 `Input.dispatchDragEvent` 僅在 Chromium 渲染引擎內部的 DOM 事件迴圈運作，無法觸發外部 Win32 HWND 的原生 OLE `IDropTarget` 回呼，因此 Tauri 的 `on_window_event` 永遠不會收到 `DragDropEvent`。
- **外部模擬不可靠**：若嘗試由外部以 `SendInput`、UI Automation 或腳本操控 Windows 檔案總管跨視窗拖放，高度依賴桌面環境、視窗座標、動畫與時序，在無外接顯示器或負載重的 CI runner 上極易造成隨機失敗與不穩定。
- **處理方式**：因此拖放開檔不在 E2E 中自動化，改列為 1.0 發行前的人工安全檢查（[manual-checks.md](../security/manual-checks.md) §3.14），驗證單檔、多檔、非 PDF 與資料夾的拖放行為。

## 在本機執行

```bash
pnpm e2e:build
```

```bash
pnpm e2e
```

- `pnpm e2e:build` 建置 release 版的 `pdf_worker` 與 app（`target/release/`，不建置安裝檔）。
- 要測其他位置的 app：設定 `E2E_APP=<pdf-reader.exe 的路徑>`（旁邊要有 `pdf_worker.exe`，語言資料在旁邊的 `tessdata`）。`Installer (Windows)` 用它對**安裝後的** app 跑一小組測試（REL-05，見 [packaging.md](packaging.md#ci)）：`open`、`settings`、`network` 與 `ocr` 的第一個測試。路徑可以有空白（`Program Files`）。
- 測試會開啟 app 視窗（有幾個也會開啟系統的開啟、另存或選擇資料夾對話框並自動回答）；執行期間不要操作滑鼠鍵盤。
- 報告：`tests/e2e/playwright-report/index.html`。
- agent 改完之後自己在 app 裡確認改動的做法（臨時的 spec、證據、不能做的事）：見 [docs/agents/verify.md](../agents/verify.md)。

## CI

`CI` workflow 的 `E2E (Windows)` job：

- 建置 release app，執行 `pnpm e2e`。
- 失敗時上傳 `e2e-results` artifact（截圖、日誌、HTML 報告），**保留 7 天**。內容只會是 `tests/corpus/` 檔案的畫面。
- `retries: 0`：不穩定的 E2E 是要修的錯誤，不用重試掩蓋。
- 一次只跑一個 app（`workers: 1`），所以同一時間只有一個機器原則值。
- Rust 快取在測試失敗時也保存（`cache-on-failure`），修正測試時不必每次重新建置 MuPDF。

## 依賴

`@playwright/test` 1.63.0（npm，Microsoft 官方套件，devDependency，版本固定）。

- 只使用它的 CDP 連線與測試執行器，**不下載任何瀏覽器**（不執行 `playwright install`）。
- 安裝時沒有 postinstall 腳本。
