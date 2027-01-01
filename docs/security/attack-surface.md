# 攻擊面清單（1.0 之前）

B4-11（#419）。這份清單給負責人在 1.0 之前做安全審查時對照：app 從哪些地方接受輸入、每個入口怎麼檢查、有哪些測試與 fuzz、還缺什麼。

- **範圍**：數的是 `main` 的 `da1c4c8`（2026-10-31），並確認到 `b19384e`（2026-11-03）為止，清單涉及的程式碼與設定都沒有改過。命令以 `src-tauri/src/lib.rs` 的 `generate_handler!` 為準，worker 的請求以 `crates/ipc_contract/src/worker.rs` 為準，都逐一數過。
- **整理方式**：由 AI（Claude）讀程式碼整理。AI 的整理不能取代人工安全審查（AGENTS.md）。寫「依程式碼」的項目，是讀程式碼得到的，沒有在 app 裡實際操作過。
- **怎麼用**：缺口與對應的 Issue 在 §10。1.0 之前要做的人工檢查在 [manual-checks.md](manual-checks.md) §3。
- **怎麼更新**：新增或修改命令、worker 請求、capability、寫入的位置或啟動的行程時，在同一個 PR 更新對應的列。CI 會自動檢查一致性（見下方 CI 一致性檢查說明）。
- **CI 一致性檢查**（#430）：由 `scripts/ci/check-security-config.mjs` 自動比對這份清單與程式碼：
  - `src-tauri/src/lib.rs` 的 `generate_handler!` 裡的每個命令，必須與 §1 各小節表格第一欄完全一致（雙向比對）；
  - `crates/ipc_contract/src/worker.rs` 的 `WorkerRequest` 變體，必須與 §2.4 表格第一欄完全一致（雙向比對）；
  - `crates/ipc_contract/src/worker.rs` 的 `WorkerEdit` 變體，必須與 §2.5 表格第一欄完全一致（雙向比對）；
  - `src-tauri/capabilities/main.json` 的每個 `allow-<名稱>` 權限必須對應 §1 的命令；非 `allow-*` 的權限必須出現在 §4；
  - 各節與小節標題中的數量標記（如 `（88 個）`、`（46 個）`、`（26 種）`、`（11 個）`）必須等於表格中的項目數，§1 大標題的數量必須等於底下各小節命令總數。
  - **失敗時怎麼修**：
    - 若新增或刪除命令：在 §1 對應的小節表格加列或刪列，並同步更新該小節標題與 §1 大標題的數量標記；
    - 若新增或修改 worker 請求或編輯：在 §2.4 或 §2.5 的表格加列或刪列，並更新標題的數量標記；
    - 若新增 capability 權限：若是命令權限（`allow-*`）確認命令已在 §1，其他權限確認已寫入 §4；
    - 修改後在本機執行 `node scripts/ci/check-security-config.mjs` 與 `node --test scripts/ci/*.test.mjs` 確認通過。

相關文件：[worker-sandbox.md](../architecture/worker-sandbox.md)、[ipc-contract.md](../architecture/ipc-contract.md)、[local-data.md](../architecture/local-data.md)、[offline-verification.md](offline-verification.md)、[fuzzing.md](fuzzing.md)、[ADR 0008](../adr/0008-pdf-worker-isolation.md)、[ADR 0009](../adr/0009-default-network-policy.md)。

## 信任邊界

| 邊界 | 不可信的一方 | 通道 | 主要的防線 |
|---|---|---|---|
| WebView → 主行程 | 前端頁面（假設可能被注入程式碼） | Tauri IPC（`ipc:`、`http://ipc.localhost`） | capability 只開放 app 自己的 138 個命令（§4）；每個命令檢查參數（§1）；前端只拿得到代號，拿不到路徑 |
| worker → 主行程 | `pdf_worker`（假設已被惡意檔案控制） | worker 標準輸入、輸出上的 postcard frame，每個 ≤ `MAX_FRAME_BYTES`（80 MiB） | 沙盒（§2.1）；每個回應都先驗證（§2.2）；逾時 |
| 掃描器 → 主行程 → 專用 worker | WIA 2.0 驅動程式送來的影像位元組（含 Windows `stisvc` 轉接的 WSD／eSCL 區域網路掃描器） | 專用 MTA 執行緒上的記憶體 `IStream`（不寫暫存檔）→ 專用沙盒 worker | `IStream::Write` 實收位元組上限 64 MiB／合計 256 MiB／200 頁／單頁逾時 300 秒；影像只在沙盒 worker 解碼並去中繼資料；主行程與 worker 不連網 |
| 檔案 → worker | PDF 與其他要讀的檔案 | 主行程開好的唯讀檔案代號，或主行程讀好的位元組 | 沙盒；程式庫見 §2.3 |
| 檔案 → 主行程 | app 資料夾的檔案；使用者匯入的語言資料、字型、`.pfx` | 主行程自己讀 | 大小上限與格式檢查（§3） |
| 網路 → 主行程 | 檢查更新的回覆 | WinHTTP，只連一個固定的網址（§5） | ≤ 1 MiB，只讀版本號 |
| 其他程式 → 主行程 | 同一個使用者的其他程式 | 命令列、第二次啟動、拖放、環境變數（§8） | 只接受檔案路徑，開檔和對話框走同一條路 |

以下各節都以這四條規則為前提：

1. 前端不傳也不收檔案路徑或 URI。路徑只在主行程與 Windows 的對話框之間；前端拿到的是文件、分頁、附件、連結、最近的檔案、字型、憑證的代號或編號（ADR 0008）。
2. worker 不能自己開任何路徑。要讀的檔案是唯讀代號（`FILE_GENERIC_READ`），要寫的檔案是只能寫的代號（`FILE_WRITE_DATA | FILE_APPEND_DATA | SYNCHRONIZE`），都由主行程開好再交給它。
3. 寫到使用者的檔案時，先寫同一個資料夾裡新建的暫存檔，寫完（存檔還要再檢查）才改名取代。批次只寫新的檔名，不取代任何檔案（§6）。
4. 只有 `src-tauri/src/update_check.rs` 會連網，而且只在使用者按「檢查更新」時（ADR 0009，§5）。

## 1. 前端能呼叫的命令（138 個）

- **數目一致**：`generate_handler!`、`src-tauri/build.rs` 的 `AppManifest::commands`、`src-tauri/capabilities/main.json` 的 `allow-*` 都是同樣的 138 個（整理時以 diff 確認）。CI 的 `scripts/ci/check-security-config.mjs` 檢查前兩者一致，也檢查 capability 只用它允許清單裡的權限。每個權限的用途寫在那份允許清單裡，下表不再重複。
- **自由文字**：沒有命令接受路徑或 URI。會帶自由文字的只有這些參數：密碼、剪貼簿的文字、搜尋字串、個資的關鍵字、註解與文字方塊的文字、表單欄位的值、書籤標題、浮水印與頁面標記的文字、簽章的理由、朗讀的純文字與語音代號、設定、OCR 語言代碼。
- **參數檢查**：參數先由 serde 解碼成固定的型別，型別不對就拒絕；再由 `crates/ipc_contract/src/validate.rs` 檢查（表中寫成 `XxxArgs`）。上限都在 `crates/ipc_contract/src/limits.rs`。主行程沒有另外限制一個 IPC 訊息的大小，參數整個解碼後才檢查（§9）。
- **對話框**：都是 Windows 的 `IFileDialog`（`src-tauri/src/file_dialog.rs`），一律加 `FOS_FORCEFILESYSTEM | FOS_DONTADDTORECENT`，只能選真的檔案，也不記入 Windows 的最近使用。另存的對話框再加 `FOS_OVERWRITEPROMPT`。
- **選到文件自己的檔案時**：寫出副本、匯出的命令都會說明不能取代，再問一次（`is_document_file`、`tell_same_file`）。例外是匯出純文字（#423）。
- **測試**：`commands.rs` 沒有單元測試。命令由 E2E 測（`tests/e2e/*.spec.ts`，操作真正的 app），背後的邏輯由各模組的單元測試測。下表寫 spec 的檔名或模組；「worker」指 `crates/pdf_worker/tests/` 的整合測試。

### 1.1 開檔與分頁（11 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `subscribe_open_events` | 用 channel 接收開檔的結果（不開放 `core:event`） | 沒有參數 | — | `open.spec.ts` |
| `open_document_dialog` | 主行程顯示開啟對話框，選到的每個 PDF 各開一個分頁 | 同時只開一個（`DIALOG_SHOWING`）；分頁 ≤ `MAX_TABS`（20）；檔案 ≤ `MAX_DOCUMENT_BYTES`（512 MiB） | 開啟對話框（`*.pdf`，可多選）；每個分頁啟動一個 worker；記入最近的檔案（§6） | `open.spec.ts`、`tabs.spec.ts`、`unicode-paths.spec.ts` |
| `retry_open` | 重試開檔失敗的分頁；已開好的文件在 worker 死掉後由主行程自動重開 | 分頁代號 | 新的 worker | `retry-open-and-cancel.spec.ts`；`documents.rs`（`a_failed_open_is_reported_and_can_be_retried_in_the_same_tab`、`a_crashed_worker_fails_one_render_then_the_document_is_reopened`）；worker `isolation.rs`（`killed_worker_is_reported_then_replaced`） |
| `unlock_tab` | 對加密文件的分頁試密碼；使用者要求時記住 | `UnlockArgs`：`check_password`（不得為空、不含 NUL、≤ `MAX_PASSWORD_BYTES` 1024 bytes） | 密碼只送到那個分頁的 worker；要記住時寫入認證管理員（§6） | `password.spec.ts`、`password-memory.spec.ts`；`credentials.rs` |
| `forget_password` | 忘記某個分頁的檔案記住的密碼 | 分頁代號 | 刪除認證管理員裡的那一筆 | `password-memory.spec.ts` |
| `forget_all_passwords` | 忘記全部記住的密碼，回傳原本有幾筆 | 沒有參數 | 刪除認證管理員裡 app 的全部項目 | `password-memory.spec.ts` |
| `get_remembered_passwords` | 記住了幾個密碼、最多能記幾個 | 沒有參數；不回傳清單、鍵或密碼 | — | `password-memory.spec.ts` |
| `pick_pages_source` | 選一個 PDF，把它的頁面插入文件（B2-06） | 先 `check_can_insert_pages` 再開對話框；檔案 ≤ `MAX_SOURCE_BYTES`（64 MiB） | 開啟對話框；文件的 worker 讀它，做成乾淨的副本（`PrepareSource`） | `merge.spec.ts`；worker `merge.rs` |
| `unlock_pages_source` | 剛選的來源檔要密碼時試密碼 | `UnlockSourceArgs`：`check_password` | 只送到那份文件的 worker | `merge.spec.ts` |
| `close_tab` | 關閉分頁，結束它的 worker | 分頁代號 | 清掉文字比較的快取 | `tabs.spec.ts` |
| `set_active_tab` | 視窗顯示哪個分頁（給視窗標題用） | 分頁代號 | — | `tabs.spec.ts` |

### 1.2 閱讀（22 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `render_page` | 渲染一頁，或一頁的一塊 | `RenderPageArgs`：`check_scale`（0.01–64）、`check_page_index`；區塊每邊 ≤ 8192 px、總像素 ≤ 4096²、座標在 2²⁰ 以內 | `Render`、`RenderRegion` | `viewer.spec.ts`、`thumbnails.spec.ts`；`documents.rs`（`regions_render_at_the_requested_scale`）；worker `isolation.rs`（`memory_limit_contains_a_huge_render`） |
| `cancel` | 以請求代號取消排隊或進行中的工作（渲染、搜尋、匯出、批次、索引搜尋） | 請求代號 | 只在主行程裡取消；worker 的 `Cancel` 目前沒有送出（§2） | `retry-open-and-cancel.spec.ts`；`render.rs`（`queued_requests_can_be_cancelled`）；`search.rs`（`cancelling_stops_before_the_next_page`、`cancel_marks_only_running_searches`）；`batch.rs`（`a_batch_is_known_until_it_ends_and_can_be_stopped`）；`Exports::cancel`（`export.rs`）無單元測試，由 `retry-open-and-cancel.spec.ts` 測試；前端的單元測試 |
| `get_outline` | 讀目錄（已檢查過） | 文件代號 | `GetOutline` | `outline-edit.spec.ts`；worker `outline.rs` |
| `get_layers` | 讀圖層清單與不在 `/Order` 裡的隱藏圖層數目（B5-05、#442） | 文件代號；回應過 `LayersResult::validate`（≤ `MAX_LAYERS` 1000 項、名稱 ≤ `MAX_LAYER_NAME_CHARS` 200 字且不含控制／隱藏格式字元、深度 ≤ `MAX_LAYER_DEPTH` 64） | `GetLayers` | `layers.spec.ts`；`documents.rs`；worker `layers.rs` |
| `toggle_layer` | 切換一個圖層在記憶體裡的顯示狀態（只改檢視、不改檔案，B5-05、#442） | `ToggleLayerArgs`：`index < MAX_LAYERS`（1000）；文件代號；切換後清該文件渲染快取 | `ToggleLayer` | `layers.spec.ts`；`documents.rs`；worker `layers.rs` |
| `get_page_text` | 一頁的文字與每個字的位置（選取、複製） | `check_page_index` | `GetPageText` | `text.spec.ts`；worker `text.rs` |
| `get_page_links` | 一頁的連結在哪裡、是哪一種 | `check_page_index` | `GetPageLinks` | worker `links.rs`；`links.rs` |
| `get_page_annotations` | 一頁的註解（不含連結、表單欄位與彈出視窗） | `check_page_index` | `GetPageAnnotations` | `annotations.spec.ts`、`ink-stamps.spec.ts` |
| `get_annotation_summary` | 整份文件的註解摘要（依閱讀順序） | 文件代號 | `AnnotationSummary` | `annotations.spec.ts`；`documents.rs` |
| `get_page_fields` | 一頁的表單欄位（值、腳本格式化後顯示的文字、選項、有沒有腳本；列出時不執行腳本） | `check_page_index` | `GetPageFields` | `forms.spec.ts` |
| `get_page_field_properties` | 一頁可編輯的表單欄位與目前屬性（含隱藏欄位與未簽名簽名欄），或說明無法編輯的原因（唯讀，B7-05、#687） | `check_page_index`；作者須同時允許 `modify` 與 `annotate`；回應過 `PageFieldProperties::validate`（≤ `MAX_FIELDS_PER_PAGE` 5000、不重複 ID、欄位文字清理與上限） | `GetPageFieldProperties` | `forms.spec.ts`；`documents.rs`；worker `form_field_edits.rs` |
| `detect_form_fields` | 從一頁的線條、方框與文字建議表單欄位，或說明無法編輯的原因（唯讀，B9-09、#929） | `check_page_index`；作者須同時允許 `modify` 與 `annotate`；回應過 `FieldDetection::validate`（≤ `MAX_DETECTED_FIELDS` 200、只有文字欄位與核取方塊、名稱不重複且合規、標籤 ≤ 1,024 B 且已清理）與頁碼比對 | `DetectFormFields` | `forms.spec.ts`；`documents.rs`；worker `form_detection.rs` |
| `get_signatures` | 離線驗證文件的簽章 | 文件代號 | `VerifySignatures` | `signatures.spec.ts`；worker `signatures.rs` |
| `get_redaction_summary` | 套用遮蔽會動到多少東西（只有數量） | 文件代號 | `SummariseRedactions` | `redaction.spec.ts` |
| `check_accessibility` | 對目前文件做十項唯讀 PDF 無障礙檢查（只回狀態、數量與受限頁碼，不含文件文字；B8-04、#834） | 文件代號；回應過 `AccessibilityReport::validate`（正好 10 項、每項 ≤ `MAX_ACCESSIBILITY_PAGES` 100 頁且遞增）與頁數上限檢查 | `CheckAccessibility` | `accessibility-check.spec.ts`；`AccessibilityCheckDialog.test.tsx`；worker `accessibility.rs` |
| `find_personal_data` | 找個資，回傳數量與遮掉一部分的預覽 | `FindPersonalDataQuery`：類別 ≤ 10 個；關鍵字只能配它的類別，不得空白，≤ 1024 bytes | `FindPersonalData` | `redaction.spec.ts`；worker `personal_data.rs` |
| `get_attachments` | 附件清單（清理過的名稱、宣稱的大小、類型是否危險） | 文件代號 | `GetAttachments` | `attachments.spec.ts`；worker `attachments.rs` |
| `save_attachment` | 把一個附件存到使用者選的地方；app 從不開啟附件（ADR 0025） | 附件代號必須在清單裡；目的地不得是文件自己的檔案（`same_file`），而且要可寫（`check_writable`） | 另存對話框（附件的副檔名，加 `*.*`）；worker 以只能寫的代號寫到暫存檔，再改名；加上 `Zone.Identifier`（來自網際網路） | `attachments.spec.ts`；`documents.rs`（`an_attachment_is_saved_as_it_is_and_marked_as_from_the_internet`）；`attachments.rs` |
| `get_document_properties` | 讀取文件的基本屬性與安全摘要（唯讀，不含路徑） | 文件代號 | `GetDocumentProperties` | `properties.spec.ts`；worker `properties.rs` |
| `get_document_fonts` | 遍歷頁面與 Form XObject 列出字型清單（可取消） | 文件代號、請求代號 | `GetDocumentFonts` | `properties.spec.ts`；worker `properties.rs` |
| `get_recognised_words` | 列出頁面已寫入的 `3 Tr` 隱形辨識詞與不可修改原因 | `check_page_index` | `GetRecognisedWords` | `correct-recognised-text.spec.ts`；`documents.rs`；worker `correct_recognised_text.rs` |
| `set_fullscreen` | 設定視窗進出全螢幕（B4-03） | `on: bool` | — | `presentation.spec.ts` |

### 1.3 連結、外部網址與檢查更新（10 個）

開啟連結分兩步：先由 `describe_*` 取得確認對話框要顯示的內容，使用者確認後才呼叫 `open_*`。兩步都在主行程經過 `src-tauri/src/links.rs` 的 `links::preview`：只允許 `http`、`https`、`mailto`（遠端參照只允許 `http`、`https`），網址轉成 ASCII（網域用 punycode）再顯示與開啟。前端只能以編號指定連結，不能給 URI。

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `describe_link`、`open_link` | 頁面上的連結 | 以文件、頁碼與連結編號指定；`links::preview` | `open_link`：`ShellExecuteW`（§7） | `links.rs`（`the_frontend_can_only_name_a_link_never_give_a_uri` 等 6 個）；人工檢查 manual-checks §2 |
| `describe_outline_link`、`open_outline_link` | 目錄項目的連結 | 以目錄項目的位置指定；同上 | 同上 | 同上 |
| `describe_remote_address`、`open_remote_address` | 遠端參照的網址（B3-08）交給瀏覽器 | 以位置指定；只允許 `http`、`https` | 同上 | `remote-references.spec.ts` |
| `describe_releases_page`、`open_releases_page` | 固定的發行頁面 | 網址是常數，也經過 `links::preview` | 同上 | `settings.spec.ts` |
| `open_default_apps_settings` | 開啟 Windows 設定的「預設應用程式」頁 | 常數 `ms-settings:defaultapps?registeredAppMachine=PDF%20Reader` | `ShellExecuteW` | 前端的單元測試；人工檢查（manual-checks §3） |
| `check_for_updates` | 唯一的網路請求（§5） | 沒有參數；同時只跑一個 | WinHTTP | `update_check.rs` 6 個；`settings.spec.ts` |

### 1.4 搜尋與文字索引（5 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `search` | 全文搜尋，結果送到 channel | `SearchArgs`：不得為空，≤ `MAX_QUERY_BYTES`（1024 bytes） | 主行程逐頁送 `SearchPage` | `search-bar.spec.ts`；worker `search_cache.rs` |
| `search_text_index` | 搜尋之前開過的文件的文字索引（ADR 0026）；結果只有檔名、頁碼與一小段文字 | `IndexSearchArgs`：同上 | 讀 app 資料夾的 `index\`（§3） | `text-index.spec.ts`；`text_index.rs` 24 個 |
| `open_indexed_document` | 以編號開啟上次索引搜尋的結果 | 索引要開著；分頁 ≤ 20；主行程確認檔案沒有改過 | 開檔，同 `open_document_dialog` | `text-index.spec.ts` |
| `get_text_index_status` | 索引有幾份文件、佔多少空間 | 沒有參數 | — | `text-index.spec.ts` |
| `clear_text_index` | 刪除索引，先刪金鑰 | 沒有參數 | 刪除 `index\` | `text-index.spec.ts`；`text_index.rs` |

### 1.5 最近的檔案與設定（9 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `get_recent_files` | 最近的檔案（名稱與代號，沒有路徑） | 沒有參數；≤ `MAX_RECENT_FILES`（20） | 讀 `recent.json` | `recent.spec.ts`；`recent.rs` |
| `open_recent_file` | 以代號開啟 | 檔案要還在 | 開檔 | `recent.spec.ts` |
| `remove_recent_file`、`clear_recent_files` | 從清單拿掉一筆，或清空 | 代號 | 寫 `recent.json` | `recent.spec.ts` |
| `get_file_recording`、`set_file_recording` | 這份文件的檔案要不要記在清單上 | 文件代號；不記錄的檔案只存雜湊，要用隨機值，取不到就拒絕 | 寫 `recent.json` | `recent.spec.ts`；`recent.rs` |
| `clear_recent_exclusions` | 忘記哪些檔案不要記錄 | 沒有參數 | 寫 `recent.json` | `recent.rs` |
| `get_settings` | 讀設定 | 沒有參數 | 讀 `settings.json` | `settings.spec.ts`；`settings.rs` |
| `set_settings` | 取代設定 | `Settings`：不接受未知的欄位；OCR 語言必須是語言代碼（`is_language_name`）；`authorName` 單行、≤ `MAX_AUTHOR_NAME_CHARS`（64 字元）、不含控制與隱藏格式字元（ADR 0035） | 寫 `settings.json`；關掉「記錄最近的檔案」時，清空清單、復原日誌與文字索引 | `settings.spec.ts`；`settings.rs` |

### 1.6 機敏文件（5 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `check_sensitive_mark` | 寫入機敏標記會怎麼樣（ADR 0010） | 文件代號 | — | `sensitive.spec.ts` |
| `set_sensitive` | 使用者確認後，在文件自己的檔案加上或拿掉機敏標記 | `SensitiveArgs`：加密文件的密碼要過 `check_password` | worker 以增量更新寫到暫存檔（`WriteIdentifier`），再取代文件的檔案；更新 `sensitive.json` | `sensitive.spec.ts`；worker `sensitive.rs`；`sensitive.rs` |
| `get_sensitive_files` | 標成機敏的檔案（名稱與代號） | 沒有參數 | 讀 `sensitive.json` | `sensitive.spec.ts` |
| `remove_sensitive_file` | 從清單拿掉一筆（檔案本身不變） | 代號 | 寫 `sensitive.json` | `sensitive.spec.ts` |
| `copy_protected_text` | 把機敏文件的文字放到剪貼簿，不進剪貼簿歷程（ADR 0004） | `check_clipboard_text`：不得為空、≤ 16 MiB、不含 NUL | 寫剪貼簿，加上不進歷程的格式；從不讀剪貼簿 | `sensitive.spec.ts`、`clipboard.spec.ts`；`clipboard.rs` |

### 1.7 編輯與存檔（13 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `apply_edit` | 一個有型別的編輯，在文件的 worker 套用（ADR 0013） | `EditArgs`：每種編輯各自的檢查（`Edit::validate`，§2.4）；作者禁止註解或修改時拒絕；undo ≤ `MAX_UNDO_EDITS`（1000）；拒絕前端送來的 `SetFieldValues`（只有主行程能記錄腳本的結果，#238）；拒絕前端帶入 `EditTextLine.ocrLines` 與任何註解編輯的 `author`（`author` 僅由主行程從 `Settings.authorName` 填入並記入復原日誌，`SetNoteText` 修改回覆時檢查無作者或符合目前顯示名稱，ADR 0035）；對僅有記憶體 OCR 的掃描頁套用 `EditTextLine` 時，主行程先送 `GetOcrPageText` 驗證並填入 `ocr_lines`（ADR 0037），若復原日誌超過 4 MiB 先以 `LimitExceeded` 拒絕且不動文件 | `Edit`、`GetOcrPageText`；寫復原日誌（§6） | `annotations.spec.ts`、`pages.spec.ts`、`forms.spec.ts`、`redaction.spec.ts`、`outline-edit.spec.ts`、`edit-page-text.spec.ts` 等；`documents.rs`（`an_author_who_forbids_annotations_is_obeyed`、`frontend_supplied_ocr_lines_is_refused_by_apply_edit`、`annotation_replies_author_permissions_edit_restriction_journal_and_hidden_render` 等） |
| `get_form_scripts` | 文件有哪些欄位有可以執行的腳本、是否啟用（#238、ADR 0021）；不執行任何東西 | 文件代號；worker 的回答過 `FoundFormScripts::validate`（≤ `MAX_SCRIPT_FIELDS`） | `GetFormScripts` | `documents.rs`；worker `form_scripts.rs` |
| `enable_form_scripts` | 使用者同意後，為這一份文件啟用表單腳本：worker 做一份副本，在副本裡打開 JavaScript | 文件代號；作者禁止填寫表單、沒有欄位腳本（只有文件層級的腳本）、或腳本在這個分頁停止過（`Tab::scripts_stopped`，worker 重啟後仍在）時主行程拒絕；腳本超過 1 MB 或文件太大時拒絕；每個請求 ≤ 2 秒（`FORM_SCRIPT_TIMEOUT_MILLIS`），逾時就結束 worker | `PrepareFormScripts`、`EnableFormScripts`；有欄位因此改變時是一個 `SetFieldValues` 編輯。**同意的畫面在前端**（#908），見 §9 | 同上 |
| `run_field_event` | 一個欄位的按鍵或送出：在副本裡執行 `K`、`V`、`C`、`F` 腳本 | `FieldEventArgs::validate`（頁碼、欄位編號、值與選取範圍）；沒有啟用時回答 `notEnabled`，什麼都不執行；同樣 ≤ 2 秒 | `RunFieldEvent`；結果是一個 `SetFieldValues` 編輯 | 同上 |
| `undo_edit` | 復原上一個編輯：worker 從保留的位元組重新開啟，再做一次其餘的編輯 | `UndoArgs`：以密碼開啟的文件要再給密碼，過 `check_password` | `Revert` | `saving.spec.ts` 等；worker `saving.rs` |
| `redo_edit` | 重做上一個復原的編輯 | 文件代號 | `Edit` | 同上 |
| `get_editable_lines` | 「編輯文字」列出一頁的行（字、位置、字級、顏色、字型特徵、右邊的空間、是否為掃描行，以及是否為僅記憶體 OCR 頁）與不能改的原因（B7-13 #750、B7-14 #751、ADR 0037） | `check_page_index`；作者禁止修改、文件已簽章，或掃描頁等待 OCR／辨識失敗／辨識逾時時整頁回答不能改；worker 的回答過 `EditableLinesPage::validate`（≤ `MAX_EDITABLE_LINES_PER_PAGE` 行、每行 ≤ `MAX_EDITABLE_LINE_BYTES`、座標在 `MAX_PAGE_SIDE_PT` 內） | `GetEditableLines` | `EditText.test.tsx`、`edit-page-text.spec.ts`；`documents.rs`；worker `edit_text_line.rs`、`edit_scanned_text.rs` |
| `recover_edits` | 套用上次執行留下的復原日誌（當機復原，B2-13） | 文件代號；日誌當成不可信的資料檢查（§3） | 讀 `recovery\` | `recovery.spec.ts`；`recovery.rs` 14 個 |
| `discard_recovered_edits` | 刪除那份復原日誌 | 文件代號 | 刪除 `recovery\` 裡的檔案 | `recovery.spec.ts` |
| `save_document` | 寫回文件自己的檔案 | 路徑只在主行程 | worker 以只能寫的代號寫到同一個資料夾的暫存檔，主行程檢查後取代；之後 `Rebase` | `saving.spec.ts`；`saving.rs` 11 個；worker `saving.rs` |
| `save_document_as` | 另存新檔 | 文件代號 | 另存對話框（`*.pdf`）；其餘同上 | `saving.spec.ts`、`unicode-paths.spec.ts` |
| `close_window` | 使用者回答未存的變更之後，關閉視窗 | `discard` 是 false 而且還有未存的變更時，拒絕並請頁面詢問使用者 | 批次還在跑時只隱藏視窗（通知區圖示留著）；否則丟掉未存的變更，關閉視窗 | `saving.spec.ts`、`batch.spec.ts` |
| `pick_stamp_image` | 選一張圖片做自訂圖章（B2-08）或浮水印（B6-06） | 先開對話框，之後才檢查文件（§9） | 開啟對話框（`*.png;*.jpg;*.jpeg`）；文件的 worker 讀它，只留像素（`PrepareStampImage`） | `ink-stamps.spec.ts`、`document-watermark.spec.ts`；worker `stamp_image.rs`、`watermark.rs` |

### 1.8 匯出、比較與副本（15 個）

寫出副本的命令都先由主行程問使用者存到哪裡，選到文件自己的檔案就說明並再問一次，然後由文件的 worker 以只能寫的代號寫到暫存檔，主行程再改名。原本的文件不變。

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `export_pages` | 匯出頁面：純文字、Markdown、Word、PNG、JPEG、PDF（拆分） | `ExportArgs`：頁面不得為空、不重複、≤ 1000（PDF ≤ 100,000）；dpi 只能是 72、150、300；每 N 頁一個檔時 N > 0、≤ 1000 個檔；作者禁止複製時拒絕；加密文件不能拆成 PDF | 純文字、Markdown、Word、PDF：另存對話框，擋文件自己的檔案（#423）。圖片、每 N 頁一個檔：選資料夾，已有的檔案要確認取代。`GetPageBlocks`、`RenderPng`、`RenderJpeg`、`ExportDocx`、`SavePages`。Markdown 由主行程寫出，文件的每個字（包括 OCR 辨識的字）都跳脫（ADR 0040，`markdown.rs`）；勾選 `recognise` 時先以 `OcrPage`、`OcrLoad`、`OcrPoll` 辨識掃描頁（與 OCR 排程相同的語言、資料與限制），結果交給分頁的 OCR 工作階段；回傳沒有辨識出文字的掃描頁數 | `export.spec.ts`（含純文字不能取代原檔、掃描頁辨識與不辨識）、`split.spec.ts`；`export.rs` 9 個；`markdown.rs`（以 CommonMark／GFM 解析器讀回）；`ocr.rs`（`recognise_for_export`、`deliver`）；worker `docx.rs`、`blocks.rs` |
| `export_annotation_summary` | 註解摘要寫成純文字或 Markdown | 作者禁止複製時拒絕 | 另存對話框，擋文件自己的檔案；`AnnotationSummary` | `annotation-summary.spec.ts`；`export.rs` |
| `export_annotations_xfdf` | 註解匯出成 ISO 19444-1 XFDF 檔（B5-09） | 作者禁止複製時拒絕 | 另存對話框，擋文件自己的檔案；`AnnotationExport`；不含路徑、作者、時間、ID | `annotation-summary.spec.ts`；`xfdf.rs` |
| `export_form_data` | 匯出目前文件已列出的非密碼表單欄位資料為 FDF、XFDF、XML 或 CSV（B9-05、#905、ADR 0042） | 作者禁止複製時拒絕；worker 回應經 `ExportedFormData::validate` 檢查（≤ 10,000 個欄位、名稱不重複且無空層級、值 ≤ `MAX_FIELD_VALUE_BYTES`、合計 ≤ 16 MiB） | 另存對話框（`.fdf`、`.xfdf`、`.xml`、`.csv`，建議 `<原檔名>.fdf`），擋文件自己的檔案；`FormDataExport`；主行程產生內容並原子化寫檔；不含密碼／隱藏／按鈕／簽章欄位，不含路徑、`/ID`、`<ids>`、作者、時間、動作與腳本；CSV 擋公式（ADR 0043） | `forms.spec.ts`；`Forms.test.tsx`；`documents.rs`；`ipc_contract` `form_data.rs`；worker `form_data_export.rs` |
| `pick_xfdf_import` | 選取並解析 XFDF 檔案，準備將註解匯入目前文件（B5-10、#447、ADR 0033） | 作者禁止註解時拒絕；開啟後於 handle 上檢查為一般檔案且 ≤ `MAX_XFDF_BYTES`（16 MiB），最多讀上限加 1 位元組；worker 解析結果經 `Validate` 檢查；若有文字方塊則批次準備字型並以復原日誌 JSON 格式（含十六進位字型子集）檢查總大小 ≤ `MAX_XFDF_IMPORT_BYTES`（3 MiB）；前端只拿到不透明編號、計數、略過原因種類與檔名，沒有路徑或 XML | 開啟對話框（僅 `*.xfdf`）；`ParseXfdf`、`PrepareTextBoxes`；主行程保管準備好的資料，確認後以 `apply_edit` 套用 `ImportAnnotations` | `annotation-summary.spec.ts`；`ImportXfdfDialog.test.tsx`；`documents.rs`、`imports.rs`、`recovery.rs`；worker `xfdf_import.rs`；fuzz `xfdf_import` |
| `pick_form_data_import` | 選取並解析 FDF、XFDF、XML 或 CSV 檔案，準備把值填進目前文件的表單（B9-05、#905、ADR 0042） | 作者禁止填寫表單時拒絕（開啟對話框之前就檢查）；格式只看四種副檔名；開啟後於 handle 上檢查為一般檔案且 ≤ `MAX_FORM_DATA_BYTES`（16 MiB），最多讀上限加 1 位元組；worker 解析結果經 `Validate` 檢查（≤ 10,000 個欄位、每個值 ≤ `MAX_FIELD_VALUE_BYTES`、widget ≤ `MAX_FORM_IMPORT_WIDGETS`、日誌大小 ≤ `MAX_FORM_IMPORT_BYTES` 3 MiB）；前端只拿到不透明編號、計數、略過原因與檔名，沒有路徑或值 | 開啟對話框（`.fdf`、`.xfdf`、`.xml`、`.csv`）；`ParseFormData`；主行程保管準備好的值，確認後以 `apply_edit` 套用 `ImportFormData` | `forms.spec.ts`；`Forms.test.tsx`、`ImportFormDataDialog.test.tsx`；`documents.rs`、`imports.rs`、`recovery.rs`；worker `form_data_import.rs`；fuzz `form_data_fdf`、`form_data_xml`、`form_data_csv` |
| `compare_text` | 比較兩份開著的文件的文字 | `CompareTextArgs`：不能和自己比；任一份的作者禁止複製時拒絕；期限 ≤ `MAX_COMPARE_DEADLINE_MILLIS`（10 秒） | 讀兩份文件的頁面文字 | `compare.spec.ts`；`src-tauri/src/compare/` |
| `export_compare_text` | 比較結果寫成純文字或 Markdown | `ExportCompareTextArgs`：同上 | 另存對話框，兩份文件自己的檔案都擋 | `compare.spec.ts` |
| `privacy_export` | 不含中繼資料的副本（B2-03） | 加密文件拒絕 | 另存對話框；`PrivacyCopy`（識別碼由主行程隨機產生） | `privacy-export.spec.ts` |
| `sanitize_copy` | 去除主動內容、附件與隱藏資料的副本（B3-15） | `SanitizeArgs`；加密文件拒絕，已簽章的文件由 worker 拒絕 | 另存對話框；`SanitizedCopy`，寫出前先做主動內容掃描 | `sanitize.spec.ts`；worker `sanitize.rs` |
| `page_marks_copy` | 加上頁碼、Bates 編號、頁首頁尾的副本（B3-16） | `PageMarksCopyArgs`：字級與邊界在範圍內；頁面遞增；文字是一行、不含控制字元與看不見的格式字元；位置不重複；Bates 的位數與起始值不溢位；加密文件拒絕 | 另存對話框；`PageMarksCopy` | `page-marks.spec.ts`；worker `page_marks.rs` |
| `compress_images` | 圖片重新編碼、縮小的副本（B3-01） | `CompressArgs`：長邊 256–16,384 px；加密文件拒絕，已簽章的文件由 worker 拒絕 | 另存對話框；`CompressedCopy` | `compress-images.spec.ts`；worker `compress.rs`；fuzz `compress_images` |
| `searchable_copy` | 加上 OCR 隱形文字層的可搜尋副本（B4-08、ADR 0028） | `SearchableCopyArgs`；加密與已簽章的文件拒絕 | 另存對話框；`SearchableCopy`（只用 worker 已有的辨識結果） | `searchable-copy.spec.ts`；worker `ocr.rs`、`searchable_copy.rs`；`documents.rs` |
| `encrypt_copy` | AES-256 加密的副本（B2-15） | `EncryptArgs`：新密碼 ≤ `MAX_NEW_PASSWORD_BYTES`（127 bytes）；要有開啟密碼或限制；有限制就要有權限密碼；兩個密碼不得相同；加密文件拒絕，已簽章的文件由 worker 拒絕 | 另存對話框；`EncryptedCopy`。沒有給權限密碼時，主行程產生 128 位元的隨機密碼；密碼用完即清除 | `encrypt.spec.ts`；worker `encrypt_copy.rs` |
| `decrypt_copy` | 解密並另存副本（#586） | `DecryptArgs`：密碼 ≤ `MAX_NEW_PASSWORD_BYTES`（127 bytes），不可為空；未加密文件拒絕，已簽章的文件由 worker 拒絕 | 另存對話框；`DecryptedCopy`。密碼用完即清除 | `decrypt.spec.ts`；worker `decrypt_copy.rs` |

### 1.9 批次、建立與合併 PDF（8 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `run_batch` | 對許多檔案做同一件事：去除中繼資料、去除 EXIF、加密、浮水印、壓縮圖片、清理、頁面標記、辨識文字並另存為可搜尋的 PDF（B3-04、B8-03、ADR 0024）。原檔不變 | `BatchArgs`：各操作的檢查同 §1.8 的副本；`searchableCopy` 的 `language` 過 `is_language_name` 且開始前檢查為已安裝語言，單頁上限 `PAGE_MILLIS`（2 分鐘）、單檔上限 `OCR_FILE_TIMEOUT`（60 分鐘）；檔案 ≤ `MAX_BATCH_FILES`（500） | 浮水印圖片的開啟對話框（新的 worker 做 `PrepareStampImage`）；開啟對話框（可多選）；選資料夾。每個檔案一個新的 worker（`searchableCopy` 重用 `OcrLoad`/`OcrPage`/`OcrPoll`/`OcrStop`/`SearchableCopy`，送 `OcrLoad` 前再檢查語言資料）；副本用不重複的新檔名，報告以 `create_new` 建立且不含辨識文字；在背景執行，通知區有圖示 | `batch.spec.ts`；`batch.rs`；`documents.rs`（`a_batch_compresses_the_pictures_of_each_file_and_refuses_a_signed_one`、`a_batch_makes_searchable_copies_of_scanned_files_and_refuses_signed_or_text_only` 等） |
| `create_pdf` | 把圖片、網頁、純文字、EPUB、XPS、SVG、Office 檔做成 PDF（B3-03） | 同時只跑一個（`CREATING`）；來源 ≤ `MAX_CREATE_SOURCES`（200）、每個 ≤ 64 MiB；不得存到來源檔上（`same_file`） | 開啟對話框（可多選）；另存對話框；新的 worker 以唯讀代號讀來源（`CreatePdf`） | `create-pdf.spec.ts`；worker `create_pdf.rs`；`documents.rs`；fuzz `create_pdf` |
| `start_merge_pdfs` | 啟動一次多份合併的專用沙盒 worker（B5-03、ADR 0032） | 沒有參數；合併寫入中拒絕 | 建立新的 `WorkerHost` | `merge_pdfs.rs`；`merge-many.spec.ts` |
| `add_merge_sources` | 選多個 PDF 加入合併清單；路徑留在主行程（B5-03、ADR 0032） | 在開啟的 handle 上檢查一般檔案、≤ `MAX_SOURCE_BYTES`（64 MiB）、合計 ≤ `MAX_SOURCES_BYTES`（128 MiB）、≤ `MAX_MERGE_SOURCES`（100 份） | 開啟對話框（`*.pdf`，可多選）；專用 worker 做 `MergeAddSource`，副本留在 worker 記憶體 | `merge_pdfs.rs`；worker `merge_many.rs`；`merge-many.spec.ts` |
| `unlock_merge_source` | 為等待密碼的加密來源試密碼或略過（B5-03、ADR 0032） | `MergeUnlockArgs`：有密碼時過 `check_password` | 密碼只送到專用 worker（`MergeAddSource`） | `merge_pdfs.rs`；worker `merge_many.rs` |
| `remove_merge_source` | 從合併清單移除一份並釋放 worker 記憶體（B5-03、ADR 0032） | `MergeRemoveArgs`：代號須在清單中 | `MergeRemoveSource` | `merge_pdfs.rs`；worker `merge_many.rs` |
| `run_merge_pdfs` | 依序放入每一份、重建目錄、寫出新 PDF 並在新分頁開啟（B5-03、ADR 0032） | `MergeRunArgs`：2–100 份、不重複、書籤標題過 `check_clean`（非空、≤ `MAX_TEXT_BYTES`）；目的地不得是任何來源檔（`same_file`）；機敏標記須由新分頁 worker 讀回相符識別碼才記入 `sensitive.json` | 另存對話框（`*.pdf`）；專用 worker 逐份 `PrepareTextBoxes`、`MergeAppend`、最後 `MergeWrite` 到暫存檔再取代，完成即結束專用 worker | `merge_pdfs.rs`；worker `merge_many.rs`；`merge-many.spec.ts`；fuzz `merge_pdfs` |
| `cancel_merge_pdfs` | 合併進行中於兩份之間取消，或關閉對話框時結束專用 worker（B5-03、ADR 0032） | 沒有參數 | 取消寫入並刪暫存檔，或直接結束專用 worker | `merge_pdfs.rs` |

### 1.10 簽章（6 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `check_signing` | 文件能不能簽，並列出文件中尚未簽署的空白簽章欄位（B9-02、#902），以及能否建立認證簽章（DocMDP，#903） | 文件代號；worker 回傳的空白欄位清單過 `WorkerResponse::EmptySignatureFields`（≤ 100 個、編號 > 0 不重複、名稱清理 ≤ 256 bytes）且主行程再檢查頁碼在文件頁數內 | `VerifySignatures`（檢查 DocMDP `/P 1`）、`ListEmptySignatureFields` | `signing.spec.ts`；`documents.rs`（`what_cannot_be_signed_is_said_before_the_user_is_asked_anything`、`sign_check_lists_empty_signature_fields_and_problems`、`a_document_certified_in_an_existing_field_still_offers_the_others`） |
| `choose_signing_file` | 選一個 PKCS #12 檔（B3-06） | 檔案 ≤ `MAX_CERTIFICATE_FILE_BYTES`（1 MiB） | 開啟對話框（`*.pfx;*.p12`）；位元組留在主行程的記憶體，前端只拿到編號與檔名 | `signing.spec.ts` |
| `list_signing_certificates` | 使用者「個人」存放區裡有私密金鑰的憑證（唯讀，ADR 0020） | ≤ `MAX_STORE_CERTIFICATES`（100）；回傳過 `Validate`（最多一張 `lastUsed: true`，指紋本身不送出） | 不開啟金鑰 | `signing.spec.ts`；`signing.rs` |
| `has_last_signing_certificate` | 設定檔是否記住一張這台電腦的簽署憑證指紋（B9-04、ADR 0020） | 沒有參數；只回傳布林值，不回傳指紋或憑證資訊 | 讀 `settings.json` | `signing.spec.ts`；`SignaturesSection.test.tsx`；`settings.rs` |
| `forget_signing_certificate` | 清除設定檔記住的這台電腦簽署憑證指紋（B9-04、ADR 0020） | 沒有參數 | 寫 `settings.json` | `signing.spec.ts`；`SignaturesSection.test.tsx`；`signing.rs`；`settings.rs` |
| `sign_document` | 做一份簽章的副本（新建簽章欄位或簽在既有空白簽章欄位，也可以是認證簽章 DocMDP；B3-06、B9-02、#903） | `SignArgs`：憑證檔的密碼過 `check_password`；理由 ≤ 256 bytes、只有一行；時區在 ±14 小時內；`place` 為 `corner` 或 `field`（欄位編號 > 0）時才可帶 `signatureImage`（結構上拒絕不可見帶圖）；`certify` 只接受 `null` 或三個 DocMDP 等級；憑證檔必須是上次選的那個，存放區的憑證必須是上次列出的 | 另存對話框，擋文件自己的檔案；若帶簽名圖片，主行程解密進 `Zeroizing<Vec<u8>>`、在記憶體交給 worker（不寫暫存 PNG）並於丟棄後清除，缺失回 `SignatureImageUnavailable`。PFX 由 Windows 匯入（§3）；worker 以增量更新準備簽章（`PrepareSignature`，簽在既有欄位時先從檔案再驗證號碼）；主行程寫入 CMS；新的 worker 驗證這份副本（`VerifySignatures`，認證簽章另確認 `/Perms /DocMDP` 與 `/P` 等級符合），再開成新分頁；只有使用這台電腦的憑證並簽署成功後，主行程寫入憑證 DER 的 SHA-256 指紋進 `settings.json`。智慧卡由 Windows 問 PIN | `signing.spec.ts`；`signing.rs` 13 個；`documents.rs`（`a_signed_copy_verifies_and_one_changed_byte_breaks_it`、`a_signed_existing_field_verifies_and_keeps_original_bytes`、`a_certified_copy_verifies_every_level_and_allows_follow_up_signatures_per_level`、`certifying_in_an_existing_field_verifies_and_the_other_field_can_still_be_signed`、`verified_copy_checks_docmdp_level_and_rejects_mismatch`、`a_saved_signature_picture_is_decrypted_for_visible_and_refused_when_missing` 等） |

### 1.11 字型與文字方塊（7 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `get_fonts` | Windows 已安裝的字型與匯入的字型（代號與名稱，沒有路徑） | 沒有參數 | 讀字型清單 | `fonts.spec.ts`、`text-box.spec.ts`；`fonts.rs` 14 個 |
| `prepare_text_box` | 把文字方塊的字做成字型的小子集（ADR 0018） | `PrepareTextBoxArgs`：`check_text_box_text`（不得空白、≤ 4096 bytes、`is_note_text`）；作者禁止註解時拒絕 | 主行程讀字型檔（≤ 64 MiB）送給 worker（`PrepareTextBox`） | `text-box.spec.ts`；worker `text_box_worker.rs`；fuzz `text_box_font` |
| `get_text_box` | 文字方塊的字、字型名稱與樣式 | `check_page_index` | `GetTextBox` | `text-box.spec.ts`；worker `text_box_worker.rs` |
| `prepare_text_line` | 「編輯文字」準備一行的新字：原字型寫得出就用原字型，否則（含掃描頁）把已安裝字型做成小子集（ADR 0018、ADR 0036，#750、#751） | `PrepareTextLineArgs`：頁碼、行號、原文字與新文字過 `check_editable_line_text`（不得空白、≤ 4096 bytes、不含控制字元與隱藏格式字元），不認得的欄位拒絕；作者禁止修改時拒絕；字型以清單的代號指定，主行程依名稱與特徵挑最多 3 個 | `CheckEditableLine`；主行程讀字型檔（≤ 64 MiB）送給 worker（`PrepareTextBox`），子集留在主行程 | `EditText.test.tsx`、`edit-page-text.spec.ts`；`documents.rs`、`text_lines.rs`；worker `edit_text_line.rs`、`edit_scanned_text.rs` |
| `import_font` | 匯入 `.ttf`、`.ttc`（B2-32） | 同時只開一個（`FONT_DIALOG_SHOWING`）；副檔名、大小（≤ 64 MiB）、檔頭（`check_import_header`）；再由新的 worker 檢查 TrueType（`InspectFont`）；匯入 ≤ `MAX_IMPORTED_FONTS`（50） | 開啟對話框；複製到 app 資料夾的 `fonts\`，更新 `metadata.json` | `fonts.spec.ts`；`fonts.rs`（`import_header_checks`、`import_refuses_bad_extension_unreadable_and_too_large`） |
| `remove_font` | 以代號移除匯入的字型 | `RemoveFontArgs` | 刪除 `fonts\` 裡的檔案 | `fonts.rs` |
| `remove_all_fonts` | 移除全部匯入的字型；Windows 的字型不動 | 沒有參數 | 同上 | `fonts.rs` |

### 1.12 OCR（6 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `get_ocr_languages` | 可用的語言（代碼與大小） | 沒有參數 | 讀內附的 `tessdata\` 與 app 資料夾的 `tessdata\` | `ocr.spec.ts`；`ocr_languages.rs` 8 個 |
| `import_ocr_language` | 匯入 `.traineddata`（B2-10、ADR 0015） | 同時只開一個（`LANGUAGE_DIALOG_SHOWING`）；名稱過 `is_language_name`，大小 ≤ 64 MiB，內容過 `check_language_data`；匯入 ≤ `MAX_IMPORTED_LANGUAGES`（20） | 開啟對話框；複製到 app 資料夾的 `tessdata\` | `ocr.spec.ts`；`crates/ipc_contract/src/ocr.rs` 10 個 |
| `remove_ocr_language` | 以代碼移除匯入的語言；內附的不能移除 | `RemoveLanguageArgs`：`is_language_name`，路徑字元進不來 | 刪除檔案 | `ocr.spec.ts`；`ocr_languages.rs` |
| `start_ocr` | 現在開始辨識文件的掃描頁 | 文件代號 | 主行程讀語言資料送給文件的 worker（`OcrLoad`），再逐頁 `OcrPage`、`OcrPoll` | `ocr.spec.ts`；`src-tauri/src/ocr.rs` 14 個；worker `ocr.rs` |
| `stop_ocr` | 停止辨識 | 文件代號 | `OcrStop` | `src-tauri/src/ocr.rs`；worker `ocr.rs` |
| `set_ocr_focus` | 先辨識使用者正在看的那一頁 | `check_page_index` | — | `src-tauri/src/ocr.rs` |

### 1.13 簽名（7 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `get_signature_images` | 列出這台電腦上已存的簽名圖片 | 沒有參數；最多回傳 `MAX_SIGNATURE_IMAGES`（10）個 | 讀取 `signatures\`，DPAPI 解密驗證；不回傳路徑 | `signatures.spec.ts`；`signature_images.rs` |
| `get_signature_image_png` | 取回某個簽名的 PNG 供畫面預覽 | `SignatureImageArgs` | 讀取 `signatures\`，DPAPI 解密驗證 | `signatures.spec.ts`；`signature_images.rs` |
| `add_signature_image` | 儲存畫的或輸入的簽名 PNG | `AddSignatureImageArgs`：`stamp_png_size`（≤ 1 MiB，長寬 ≤ 1024）；已有 10 個時拒絕 | DPAPI 加密寫入 `signatures\<id>.sig`（先寫暫存檔再改名） | `signatures.spec.ts`；`signature_images.rs` |
| `import_signature_image` | 從檔案對話框選一張圖片做簽名 | 同圖片印章（長寬 ≤ 1024，≤ 1 MiB）；已有 10 個時拒絕 | 開啟對話框（`*.png;*.jpg;*.jpeg`）；worker 解碼只留像素；DPAPI 加密寫入 `signatures\` | `signatures.spec.ts`；`signature_images.rs` |
| `remove_signature_image` | 刪除一個已存的簽名 | `SignatureImageArgs` | 刪除 `signatures\<id>.sig` | `signatures.spec.ts`；`signature_images.rs` |
| `remove_all_signature_images` | 刪除全部已存的簽名 | 沒有參數 | 刪除整個 `signatures\` 資料夾與暫存檔 | `signatures.spec.ts`；`signature_images.rs` |
| `prepare_signature_stamp` | 將已存的簽名放入文件的暫存圖片 | `PrepareSignatureStampArgs`；文件需有 `annotate` 權限；圖片數量上限 | DPAPI 解密放入文件的圖片清單，回傳印章圖片代號與大小 | `signatures.spec.ts`；`documents.rs` |

### 1.14 朗讀（5 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `get_speech_voices` | 列出 Windows 本機已安裝的離線語音（代號、名稱與語言） | 沒有參數；最多回傳 `MAX_SPEECH_VOICES`（512）個 | 獨立 COM 執行緒呼叫 WinRT `SpeechSynthesizer::AllVoices`（不連網、不寫檔） | `read-aloud.spec.ts`；`speech.rs` |
| `speak_text` | 以已安裝的離線語音合成純文字並在記憶體播放，詞界與狀態透過 channel 送回 | `SpeakArgs`：純文字不得空白、不含 NUL、≤ `MAX_SPEECH_TEXT_BYTES`（16 KiB，前端依句子／段落分段，每段最多 2,000 UTF-16 單位）；速度 `0.5`–`6.0`（有限數）；語音 id ≤ 512 bytes 且必須與 `AllVoices` 清單完全一致（不當路徑或登錄機碼用）；錯誤訊息不含文字 | 只呼叫 `SynthesizeTextToStreamAsync`（禁止 SSML）與 `MediaSource::CreateFromStream`（禁止 URI／檔案）；一次只唸一段 | `read-aloud.spec.ts`；`speech.rs`（假引擎與 WinRT 純文字／SSML 測試） |
| `pause_speech` | 暫停目前進行中的朗讀 | 沒有參數 | 獨立 COM 執行緒呼叫 `MediaPlayer::Pause` | `speech.rs` |
| `resume_speech` | 繼續已暫停的朗讀 | 沒有參數 | 獨立 COM 執行緒呼叫 `MediaPlayer::Play` | `speech.rs` |
| `stop_speech` | 停止目前進行中的朗讀 | 沒有參數 | 獨立 COM 執行緒停止並釋放 `MediaPlayer`；視窗／app 關閉時亦自動停止 | `read-aloud.spec.ts`；`speech.rs` |

### 1.15 從掃描器掃描（9 個）

| 命令 | 做什麼 | 主行程的檢查與上限 | 對話框、寫入、行程 | 測試 |
|---|---|---|---|---|
| `scan_list_devices` | 透過 WIA 2.0 列出本機與系統已安裝的掃描器（來源、色彩、解析度、傳輸標示） | 沒有參數；最多回傳 `MAX_SCAN_DEVICES`（64）台、每來源最多 `MAX_SCAN_RESOLUTIONS`（32）組 DPI；不回傳系統路徑 | 專用 MTA 執行緒呼叫 `IWiaDevMgr2`（不用系統對話框） | `scan.spec.ts`；`scan::` 單元測試 |
| `scan_start` | 開始一次平台或送紙器掃描，進度與縮圖透過 channel 送回 | `ScanStartArgs`：裝置 ID 非空且 ≤ 512 bytes、DPI 介於 `MIN_SCAN_DPI`–`MAX_SCAN_DPI`（50–2400）、不允許同時重入同一台尚未結束的裝置；單頁原始影像 ≤ 64 MiB（`IStream` 實收截斷）、未釋放合計 ≤ 256 MiB、總頁數 ≤ `MAX_SCAN_PAGES`（200）、單頁逾時 300 秒 | 專用 MTA 執行緒 `IWiaTransfer::Download` 寫進記憶體 `BoundedStream`（不寫暫存檔）→ 專用沙盒 worker `ScanAddPage`（完成後主行程即釋放原始位元組） | `scan::` 單元測試；worker `scan_pdf.rs` |
| `scan_cancel` | 取消目前進行中的掃描並立即恢復介面 | 沒有參數；遲到頁面一律丟棄，該裝置維持忙碌鎖定直到硬體結束 | 跨執行緒 GIT 呼叫 `IWiaTransfer::Cancel` | `scan::` 單元測試；`Scan.test.tsx` |
| `scan_remove_page` | 從掃描清單移除一頁並釋放記憶體 | `ScanPageRemoveArgs`：頁代號須存在於工作階段 | 釋放該頁單頁 PDF 緩衝區 | `scan::` 單元測試；`Scan.test.tsx` |
| `scan_rotate_page` | 旋轉已掃描的一頁（90° 倍數） | `ScanPageRotateArgs`：頁代號須存在、`Rotation` 固定枚舉 | 僅更新工作階段中的旋轉狀態 | `scan::` 單元測試；`Scan.test.tsx` |
| `scan_move_page` | 調整已掃描頁面的順序 | `ScanPageMoveArgs`：頁代號須存在、目標索引 `< MAX_SCAN_PAGES`（200） | 僅更新工作階段中的頁面順序 | `scan::` 單元測試；`Scan.test.tsx` |
| `scan_create_pdf` | 將所有已掃描頁面組裝成新 PDF 並於新分頁開啟 | 沒有路徑參數；須至少 1 頁且 ≤ `MAX_SCAN_PAGES`（200） | 另存對話框（`*.pdf`）；專用沙盒 worker 逐頁 `ScanAppendPage` 並以只能寫的暫存檔 handle 執行 `ScanWritePdf`，檢查後改名取代，最後釋放工作階段與 worker | `scan::` 單元測試；worker `scan_pdf.rs` |
| `scan_prepare_insert` | 將所有已掃描頁面組裝成乾淨來源 PDF 並交給目前文件，回傳 `SourceId` 供 `Edit::InsertPages` 插入 | 沒有路徑參數；以 `DocumentId` 指定文件；檢查作者組合／修改權限、頁數上限、復原歷程上限，以及單次來源 ≤ `MAX_SOURCE_BYTES`（64 MiB）與文件來源合計 ≤ `MAX_SOURCES_BYTES`（128 MiB）／`MAX_SOURCES`（16 份）；超限拒絕且保留掃描頁面 | 專用沙盒 worker 逐頁 `ScanAppendPage` 後以 `ScanBuildSource` 產出記憶體 PDF（不寫檔），交由文件 `Sources` 保管，成功後立即釋放掃描工作階段與專用 worker | `scan.spec.ts`；`scan::` 單元測試；`Scan.test.tsx`；worker `scan_pdf.rs` |
| `scan_close_session` | 關閉對話框或視窗時取消掃描並釋放所有緩衝區與專用 worker | 沒有參數 | 取消進行中的掃描、清空記憶體並結束專用 worker | `scan::` 單元測試；`Scan.test.tsx` |

## 2. worker

### 2.1 沙盒

`pdf_worker.exe` 只由 `crates/sandbox` 的 `Sandboxed::spawn`（`CreateProcessAsUserW`）啟動，細節見 [worker-sandbox.md](../architecture/worker-sandbox.md) 與 ADR 0008。

| 限制 | 內容 | 測試（`crates/sandbox/tests/sandbox.rs`，另註明的除外） |
|---|---|---|
| Job Object | 關閉時結束、只能有 1 個行程、記憶體 ≤ 2 GiB、未處理的例外直接結束、UI 限制 | `memory_limit_is_enforced`、`peak_memory_is_reported`、`kill_terminates_the_process`、`dropping_the_handle_kills_the_process`、`cannot_start_child_processes` |
| 權杖 | restricted token（`DISABLE_MAX_PRIVILEGE`）、Low integrity | `runs_at_low_integrity`；worker `isolation.rs`（`worker_runs_at_low_integrity_in_an_app_container`） |
| AppContainer | `PdfReader.Worker`，沒有任何 capability：不能連網，讀不到使用者的檔案 | `network_is_blocked_even_to_localhost`、`cannot_read_user_files`、`cannot_write_to_user_locations`、`root_certificates_are_readable`、`system_fonts_are_readable`、`app_container_profile_can_be_deleted`；`installer_hooks.rs`（`uninstaller_deletes_the_worker_profile`） |
| 行程的緩解措施 | 停用 win32k、ACG、ASLR、嚴格的代號檢查、不載入遠端與 Low integrity 位置的映像、優先 System32、停用舊的擴充點、`CHILD_PROCESS_RESTRICTED` | `win32k_is_unavailable`、`cannot_start_child_processes` |
| 繼承的東西 | 只有 3 個 pipe 代號；環境變數只有 `SystemRoot` 與 `LOCALAPPDATA`；`DETACHED_PROCESS`；工作目錄是 System32 | `pipes_carry_stdin_and_stdout`、`environment_is_minimal` |
| 檔案代號 | 讀的只能讀，寫的只能寫 | `duplicated_file_handles_are_read_only`、`duplicated_write_handles_are_write_only` |
| 執行檔 | 不匯入任何網路 API | worker `isolation.rs`（`worker_binary_imports_no_networking`） |

已接受的限制（§9）：不是 LPAC；worker 的執行檔放在使用者擁有的位置時（例如開發建置），主行程會改它的 ACL，讓 AppContainer 能執行它。

### 2.2 主行程怎麼對待 worker 的回應

- 每個 frame 先以 postcard 解碼，再經 `WorkerResponse::validate`（`crates/ipc_contract/src/validate.rs`，涵蓋每一種回應）。解碼失敗、驗證失敗、第一個 frame 不是相符的 `Hello`：停止 worker，回報 `protocolViolation`，下一個請求啟動新的 worker（`crates/worker_host/src/lib.rs`）。
- 期限：握手 10 秒，一般請求 30 秒，存檔類 5 分鐘（`SAVE_TIMEOUT`）。worker 當掉、逾時、違反協定，都當成這份文件的 worker 遺失。
- 文件的檔案 ≤ `MAX_DOCUMENT_BYTES`（512 MiB），在交給 worker 之前檢查。
- 處理缺口（已在 #422 修正）：
  - 期限從送出開始算，延遲或晚到的回應不會重新計時；
  - 編號不相符（含 0、未來編號或過去編號）或種類不符（`is_expected_response`、`unexpected_on`）時視為協定違規，停止 worker 並將文件標記為 lost；
  - `worker_host/tests/replies.rs` 以 `fake_worker` 完整測試協定違規（無效 frame、驗證失敗、編號 0、未來編號、延遲送不相符編號、種類不符、重複 Hello、逾時）會停止 worker 且下一個請求啟動新 worker 成功。
- 測試：`crates/ipc_contract` 的驗證測試；worker `isolation.rs`（`worker_errors_are_reported_not_fatal`、`killed_worker_is_reported_then_replaced`、`slow_requests_time_out_and_the_worker_is_stopped`）；`documents.rs`（`test_prepare_inserted_text_boxes_crashed_worker_marks_document_lost`）。fuzz `worker_messages` 確認兩個方向的解碼與驗證不會 panic。

### 2.3 worker 裡解析不可信輸入的程式庫

| 程式庫 | 解析什麼 | `unsafe` | fuzz |
|---|---|---|---|
| MuPDF 1.28.7（`mupdf` =0.8.0、`mupdf-sys` =0.8.0，兩者皆來自 fork git，關閉 Markdown 讀取器並保留 Tesseract 修正，見 [mupdf-binding.md](../architecture/mupdf-binding.md)） | PDF（含內嵌的字型與圖片；使用者同意後，表單欄位的 JavaScript 由內附的 MuJS 執行，#238）、PNG、JPEG、EPUB、HTML、SVG、XPS、docx、xlsx、pptx、純文字 | C 程式庫；`owner_password.rs` 直接呼叫 C 函式 | `open_document`、`create_pdf`、`compress_images`、`exif_clean`、`stamp_image`、`field_events`；缺的見 #426、#427 |
| Tesseract、Leptonica（MuPDF 內建的 Artifex 版本） | `.traineddata`、掃描頁的像素 | C++、C；呼叫集中在 `ocr.rs` | `ocr`（#431） |
| skrifa 0.49、subsetter 0.2.6 | 文字方塊與匯入用的字型 | 純 Rust，沒有 `unsafe` | `text_box_font`（含 `InspectFont`，#428） |
| quick-xml =0.43.0（`default-features = false`） | 匯入註解的 XFDF XML 檔（B5-10、#447、ADR 0033）；匯入表單資料的 XFDF 與 XML 檔（B9-05、#905、ADR 0042） | 純 Rust，解析模組 `#![forbid(unsafe_code)]`，不遞迴，拒絕 DOCTYPE 與自訂實體 | `xfdf_import`、`form_data_xml` |
| app 自己的 FDF 與 CSV 讀取器（`engine/form_data/`） | 匯入表單資料的 FDF 與 CSV 檔（B9-05、#905、ADR 0042、ADR 0043） | 純 Rust，`#![forbid(unsafe_code)]`，不遞迴，FDF 拒絕串流、加密與成環的參照 | `form_data_fdf`、`form_data_csv` |
| Windows CryptoAPI（`crypt.rs`） | 簽章的 CMS 與憑證；憑證鏈只用本機的快取 | Windows | 沒有：Linux 的 fuzz 跑不到（#426 只 fuzz 讀簽章欄位） |
| jpeg-encoder 0.7.1 | 只編碼 worker 自己渲染的像素，不解析輸入 | 純 Rust（不開 `simd`） | 不需要 |

### 2.4 worker 的請求（78 個）

除了另外註明的，請求都送到那個分頁自己的 worker（ADR 0012）。用新的 worker 的有：驗證剛簽好的副本、批次的每個檔案、`CreatePdf`、`InspectFont`、批次的浮水印圖片、多份合併專用 worker（`MergeAddSource`、`MergeRemoveSource`、`MergeAppend`、`MergeWrite`），以及掃描專用 worker（`ScanAddPage`、`ScanAppendPage`、`ScanWritePdf`、`ScanBuildSource`）。

| 請求 | 讀或寫什麼 | 程式碼（`crates/pdf_worker/src/`） | 測試 | fuzz |
|---|---|---|---|---|
| `Open` | PDF（唯讀代號）與可能的密碼；開啟時掃描主動內容 | `engine.rs`、`scan.rs`、`owner_password.rs` | worker `isolation.rs`、`encryption.rs`、`corpus_crypto.rs`、`active_content.rs`、`password_key.rs` | `open_document`（無密碼）；`read_document`（帶密碼路徑，#426） |
| `Render`、`RenderRegion` | 頁面的內容 | `engine.rs` | worker `isolation.rs`；`viewer.spec.ts` | `open_document` |
| `RenderPng`、`RenderJpeg` | 同上，再編成 PNG 或 JPEG | `engine.rs`、`jpeg.rs` | `export.spec.ts`；`jpeg.rs` | 渲染的部分：`open_document` |
| `GetOutline` | 目錄 | `engine/outline.rs` | worker `outline.rs` | `open_document` |
| `GetLayers`、`ToggleLayer` | `/OCProperties` 與圖層清單（只用 `mupdf` 安全 API，無 `unsafe`）；切換只改記憶體狀態並清文字快取（B5-05、#442） | `engine/layers.rs` | worker `layers.rs`；`documents.rs`；`layers.spec.ts` | `worker_messages` |
| `GetPageLinks` | 連結與它們的 URI | `engine.rs` | worker `links.rs` | `open_document` |
| `GetPageAnnotations` | 註解 | `engine/annotations.rs` | worker `merge.rs`、`stamp_image.rs`、`text_box_worker.rs`；`annotations.spec.ts` | `read_document`（前兩頁，#426） |
| `GetPageFields` | 表單欄位 | `engine/forms.rs`（沒有單元測試） | `forms.spec.ts` | `read_document`（前兩頁，#426） |
| `GetFormScripts` | 從 `/AcroForm /Fields` 走訪欄位的 `K`、`F`、`V`、`C` 腳本與 `/CO`，只量長度、不執行（#238、ADR 0021） | `engine/form_scripts.rs` | worker `form_scripts.rs` | `field_events`、`worker_messages` |
| `PrepareFormScripts` | 把文件寫成記憶體裡的副本（≤ 128 MiB）再開啟；JavaScript 還是關的 | `engine/form_scripts.rs` | 同上 | 同上 |
| `EnableFormScripts` | 在副本裡打開 JavaScript，MuPDF 這時執行文件層級的腳本；接著照 `/CO` 計算一次 | `engine/form_scripts.rs` | 同上 | 同上 |
| `RunFieldEvent` | 在副本裡執行一個欄位事件的腳本，回傳改變的欄位值與被擋下的動作 | `engine/form_scripts.rs` | 同上 | 同上 |
| `GetPageFieldProperties` | 一頁可編輯表單欄位的目前屬性（含隱藏欄位與未簽名簽名欄；唯讀不改文件，B7-05、#687） | `engine/form_edits.rs` | worker `form_field_edits.rs`；`documents.rs`；`forms.spec.ts` | `read_document`（前兩頁，斷言通過驗證）、`worker_messages` |
| `DetectFormFields` | 從一頁的線條、方框與文字建議表單欄位（唯讀，B9-09、#929）；自訂 device 走過頁面內容，超過路徑線段、圖形、文字段、比對次數或建議數的上限（`MAX_DETECTION_*`、`MAX_DETECTED_FIELDS`）回 `TooComplex` | `engine/form_detection.rs`、`engine/form_detection/geometry.rs` | worker `form_detection.rs`；`documents.rs`；`forms.spec.ts` | `read_document`（前兩頁，斷言通過驗證）、`worker_messages` |
| `VerifySignatures` | 簽章欄位、簽章字典、CMS | `engine/signatures.rs`、`signatures.rs`、`crypt.rs` | worker `signatures.rs`、`signature_poc.rs`；`signatures.spec.ts` | `read_document`（簽章欄位部分，#426） |
| `ListEmptySignatureFields` | 文件中尚未簽署的 `/FT /Sig` 欄位（無 `/V`、Widget 位於頁面上，最多 `MAX_EMPTY_SIGNATURE_FIELDS` 100 個；清理完整名稱 ≤ 256 bytes，標出 `/Lock`、`/SV`、多個 Widget，依頁碼與由上而下排序；B9-02、#902） | `engine/signatures.rs` | worker `signatures.rs`、`engine/signing.rs`；`documents.rs`（`sign_check_lists_empty_signature_fields_and_problems`、`a_document_certified_in_an_existing_field_still_offers_the_others`）；`signing.spec.ts` | `read_document`（斷言通過驗證）、`worker_messages` |
| `SummariseRedactions` | 遮蔽標記會蓋到的東西 | `engine/redaction.rs` | `redaction.rs` 的單元測試；`redaction.spec.ts` | `read_document`（#426） |
| `CheckAccessibility` | 十項唯讀 PDF 無障礙檢查（結構樹走訪受深度／節點／項目與時間上限保護，防循環，不回傳文件文字；B8-04、#834） | `engine/accessibility.rs` | `engine/accessibility.rs` 單元測試；worker `accessibility.rs`；`accessibility-check.spec.ts` | `read_document`、`worker_messages` |
| `FindPersonalData` | 頁面文字 | `engine/personal_data.rs` | worker `personal_data.rs` | `read_document`（#426） |
| `GetPageText` | 頁面文字 | `engine.rs`、`text_cache.rs` | worker `text.rs` | `read_document`（前兩頁，#426） |
| `GetPageBlocks` | 一頁的文字區塊與圖片區塊（外框、文字、行數、字級、粗體），給 Markdown 匯出；`source` 說是文字頁、OCR 辨識的掃描頁（區塊是記憶體中 OCR 結果的段落，沒有圖片）或沒有辨識的掃描頁（沒有區塊）；本身不辨識。≤ `MAX_PAGE_BLOCKS`（2,000）個、文字合計 ≤ `MAX_PAGE_TEXT_CHARS`，每個區塊與 `source` 的組合經 `Validate` 檢查（#855、ADR 0040） | `engine/blocks.rs` | worker `blocks.rs`（含 `scanned-text.pdf`、`scanned-two-columns.pdf`）；`validate.rs`；`export.spec.ts` | `read_document`（前兩頁，斷言通過驗證）、`worker_messages`（三種 `source` 的種子） |
| `SearchPage` | 頁面文字 | `search.rs` | worker `search_cache.rs` | `open_document`（前兩頁） |
| `AnnotationSummary` | 每一頁的註解，與註解蓋住的文字 | `engine.rs` | `engine.rs` 的單元測試；`annotation-summary.spec.ts` | `read_document`（#426） |
| `AnnotationExport` | 每一頁的註解與幾何資料，匯出 XFDF（B5-09） | `engine/xfdf.rs` | worker `engine::xfdf`；`annotation-summary.spec.ts` | `read_document`（#426） |
| `FormDataExport` | 整份文件 app 列出的表單欄位（不含隱藏、按鈕、簽章與密碼欄位）的完整名稱、種類與目前值（含未儲存填寫），匯出表單資料（B9-05、#905、ADR 0042） | `engine/forms.rs` | worker `form_data_export.rs`；`documents.rs`；`forms.spec.ts` | `read_document`（斷言通過驗證） |
| `ParseXfdf` | 以 `#![forbid(unsafe_code)]` 非遞迴解析 XFDF 位元組（≤ 16 MiB、僅 UTF-8、拒絕 DOCTYPE 與未宣告實體、層數 ≤ 32、≤ 10,000 筆、日誌投影 ≤ 3 MiB），依頁面轉換為頁面座標並對應樣式；只讀不改文件（B5-10、#447、ADR 0033） | `engine/xfdf_import.rs` | worker `xfdf_import.rs`；`documents.rs`；`annotation-summary.spec.ts` | `xfdf_import`、`worker_messages` |
| `ParseFormData` | 以 `#![forbid(unsafe_code)]` 非遞迴解析 FDF、XFDF、XML 或 CSV 位元組（≤ 16 MiB；FDF 拒絕串流、加密、找不到或成環的參照，≤ `MAX_FDF_OBJECTS` 個物件；XML 拒絕 DOCTYPE 與未宣告實體；層數 ≤ 32；CSV 只接受一列值），以完整名稱對應到 app 列出的欄位並以 `setFieldValue` 的規則檢查；腳本、動作與附加檔案不讀、只計數；只讀不改文件（B9-05、#905、ADR 0042） | `engine/form_data.rs`、`engine/form_data/` | worker `engine/form_data/tests.rs`、`form_data_import.rs`；`documents.rs`；`forms.spec.ts` | `form_data_fdf`、`form_data_xml`、`form_data_csv`、`worker_messages` |
| `GetAttachments` | 附件清單 | `engine/attachments.rs`（沒有單元測試） | worker `attachments.rs` | `read_document`（#426） |
| `WriteAttachment` | 解碼附件（≤ 512 MiB），寫到只能寫的代號 | `engine/attachments.rs` | worker `attachments.rs` | `read_document`（至多前 2 個，上限 1 MiB，#426） |
| `GetDocumentProperties` | 基本中繼資料、加密方式、簽章數量與附件數量 | `engine/properties.rs` | worker `properties.rs` | `read_document` |
| `GetDocumentFonts` | 頁面與 Form XObject 裡的字型清單 | `engine/properties.rs` | worker `properties.rs` | `read_document` |
| `GetRecognisedWords` | 頁面的 `3 Tr` 隱形辨識文字詞清單 | `engine/recognised_text.rs` | worker `correct_recognised_text.rs` | `read_document` |
| `GetEditableLines` | 頁面內容的行：結構化文字（含圖片區塊）對到內容過濾走訪的字形（`no_update`、不複製 Form），掃描頁檢查單圖版面、格式與像素上限（≤ `MAX_PIXELS`、`MAX_SIDE`）；無自有文字但有記憶體 OCR 的單圖掃描頁列出辨識行（`memory_ocr: true`，≤ `MAX_OCR_EDIT_LINES`），等待／失敗／逾時回報對應原因；只讀不改 | `engine/edit_text.rs` | worker `edit_text_line.rs`（含只列行存檔位元組相同）、`edit_scanned_text.rs` | `edit_document`（`EditTextLine` 先列行） |
| `CheckEditableLine` | 再列一次、比對原文字，判斷原字型能否寫新字（讀 `ToUnicode` ≤ 1 MiB、`CIDToGIDMap`）；掃描行（含僅記憶體 OCR 頁）一律回報不用原字型 | `engine/edit_text.rs` | worker `edit_text_line.rs`、`edit_scanned_text.rs` | `worker_messages` |
| `GetOcrPageText` | 僅由主行程在套用 `EditTextLine` 前查詢該頁是否為「無自有文字且有記憶體 OCR」並取回辨識文字（`recognised: true`、≤ `MAX_OCR_EDIT_LINES` 行、≤ `MAX_PAGE_TEXT_CHARS` 字元），只讀不改（ADR 0037） | `engine/edit_text.rs` | worker `edit_scanned_text.rs`；`documents.rs` | `worker_messages` |
| `GetTextBox` | 文字方塊註解 | `engine/text_box.rs` | worker `text_box_worker.rs` | `read_document`（前兩頁，#426） |
| `Edit` | 52 種編輯（§2.5） | `engine.rs`、`engine/form_edits.rs` 等 | worker `saving.rs`、`merge.rs`、`outline_edit.rs`、`stamp_image.rs`、`text_box_worker.rs`、`watermark.rs`、`links.rs`、`correct_recognised_text.rs`、`edit_text_line.rs`、`edit_scanned_text.rs`、`replies.rs`、`xfdf_import.rs`、`form_data_import.rs`、`form_field_edits.rs`、`form_detection.rs` | `edit_document`（51 種）；`field_events`（`SetFieldValues`） |
| `ExportDocx` | 頁面的文字、圖片與（`keep_layout = true` 時）段落、表格、多欄、頁首頁尾、清單、圖文並排與直書的版面，寫成 .docx（#877、#878、#879） | `engine/docx.rs`、`engine/docx/layout.rs`、`engine/docx/layout/vertical.rs`、`engine/docx/hf.rs`、`engine/docx/list.rs` | worker `docx.rs` | `open_document`（兩種 `keep_layout` 值） |
| `Revert` | 從保留的位元組重新開啟，再做一次編輯 | `engine.rs` | worker `saving.rs`、`merge.rs` | `edit_document` |
| `Reopen` | 同 `Revert`，並帶著已辨識的文字、圖層的顯示與格式腳本做出來的顯示文字；執行表單腳本的副本留著，不重新啟用也不執行腳本；文件寫出後，下一個編輯或已簽章的文件再次存檔之前用 | `serve.rs`、`engine.rs` | `documents.rs`（真正的 worker） | `edit_document` |
| `Rebase` | 把剛存的檔案當成 undo 的起點；只保留位元組，不解析 | `serve.rs` | worker `saving.rs` | 不需要 |
| `Save` | 寫出整份文件；已簽章的文件以增量更新 | `engine.rs` | worker `saving.rs`、`save_poc.rs` | `text_box_font`、`edit_document` |
| `SavePages` | 只寫出某些頁 | `engine.rs` | worker `saving.rs`；`split.spec.ts` | `edit_document` |
| `PrivacyCopy` | 不含中繼資料的副本 | `privacy.rs` | `privacy-export.spec.ts` | `edit_document` |
| `CompressedCopy` | 解碼圖片再重新編碼 | `compress.rs`、`jpeg.rs` | worker `compress.rs` | `compress_images` |
| `SearchableCopy` | 把 worker 已有的 OCR 辨識結果寫成隱形文字層副本（ADR 0028） | `engine/searchable_copy.rs` | worker `searchable_copy.rs`、`ocr.rs` | `ocr`（辨識部分） |
| `ExifCleanCopy` | 拿掉圖片裡的中繼資料，不重新編碼 | `exif.rs` | worker `exif_clean.rs` | `exif_clean` |
| `SanitizedCopy` | 清理過的副本 | `engine/sanitize.rs` | worker `sanitize.rs` | `edit_document` |
| `EncryptedCopy` | 加密的副本；密碼用完即清除 | `engine.rs` | worker `encrypt_copy.rs` | `edit_document` |
| `DecryptedCopy` | 沒有密碼與限制的副本；密碼用完即清除 | `engine.rs` | worker `decrypt_copy.rs` | `edit_document` |
| `WatermarkCopy` | 加上文字或圖片浮水印的副本 | `engine/watermark.rs` | worker `watermark.rs` | `edit_document` |
| `PageMarksCopy` | 加上頁面標記的副本 | `engine/page_marks.rs` | worker `page_marks.rs` | `edit_document` |
| `WriteIdentifier` | 以增量更新寫入或拿掉 app 的文件識別碼（ADR 0010） | `engine/identifier.rs` | worker `sensitive.rs` | `edit_document` |
| `PrepareSignature` | 以增量更新加上簽章欄位或簽進既有的空白簽章欄位（只認號碼並先從檔案再檢查一次），留空位給 CMS（可見簽章帶圖時驗證 PNG 並重解碼像素為 `/I` XObject；認證簽章加上 DocMDP `/Reference` 與 Catalog `/Perms /DocMDP` 並拒絕已有簽章或 `/DocMDP` 的文件） | `engine/signing.rs`、`engine/signatures.rs` | worker `engine/signing.rs`；`documents.rs`（`a_prepared_copy_is_signed_in_its_room_and_nowhere_else`、`a_signed_existing_field_verifies_and_keeps_original_bytes`、`a_certified_copy_verifies_every_level_and_allows_follow_up_signatures_per_level`、`certifying_in_an_existing_field_verifies_and_the_other_field_can_still_be_signed`、`a_saved_signature_picture_is_decrypted_for_visible_and_refused_when_missing`）；`signing.spec.ts` | `edit_document` |
| `PrepareSource` | 另一個 PDF（唯讀代號、可能的密碼）做成乾淨的副本 | `engine.rs` | worker `merge.rs` | `edit_document` |
| `MergeAddSource`、`MergeRemoveSource`、`MergeAppend`、`MergeWrite` | 多份合併專用 worker：唯讀代號準備乾淨副本與目錄留在記憶體（合計 ≤ 128 MiB）、移除副本、逐份放入頁面與註解、重建純標題與頁碼目錄並完整重寫到只能寫的代號（B5-03、ADR 0032） | `serve.rs`、`engine.rs`、`engine/outline.rs` | worker `merge_many.rs`；`merge_pdfs.rs` | `merge_pdfs` |
| `PrepareStampImage` | PNG 或 JPEG（≤ 16 MiB） | `engine/stamp_image.rs` | worker `stamp_image.rs`、`watermark.rs` | `stamp_image`（#428） |
| `PrepareTextBox`、`PrepareTextBoxes` | 字型檔（≤ 64 MiB） | `engine/text_box.rs`、`engine/text_box/` | worker `text_box_worker.rs`、`fonts.rs` | `text_box_font` |
| `InspectFont` | 要匯入的字型檔 | `engine/text_box/font.rs` | worker `text_box_worker.rs` | `text_box_font`（#428） |
| `CreatePdf` | 圖片、HTML、純文字、EPUB、XPS、SVG、docx、xlsx、pptx（唯讀代號） | `engine/create.rs` | worker `create_pdf.rs` | `create_pdf` |
| `ScanAddPage`、`ScanAppendPage`、`ScanWritePdf`、`ScanBuildSource` | 掃描專用 worker：解碼單頁掃描影像（JPEG 去 EXIF、TIFF／BMP 解像素以 Flate 壓縮，≤ 64 MiB、≤ 6,400 萬畫素）產出乾淨單頁 PDF 與 PNG 縮圖；依旋轉逐頁組裝，寫到只能寫的代號（建立 PDF）或回傳 ≤ 64 MiB 記憶體 PDF 位元組（插入目前文件），皆不含 `/Info`（B7-07、ADR 0031） | `engine/scan_page.rs`、`serve.rs` | worker `scan_pdf.rs`；`scan::` 單元測試 | `create_pdf` |
| `OcrLoad` | `.traineddata`（≤ 64 MiB；worker 再跑一次 `check_language_data`） | `ocr.rs` | worker `ocr.rs` | `ocr`（#431） |
| `OcrPage`、`OcrPoll`、`OcrStop` | 掃描頁：判斷、渲染成灰階、辨識、做成文字層；每一行另記是否為區塊或段落的開頭（`TessPageIteratorIsAtBeginningOf`，#855） | `engine/ocr.rs`、`ocr_worker.rs`、`text_layer.rs` | worker `ocr.rs`、`ocr_worker.rs`、`search_cache.rs` | `ocr`（#431） |
| `Close` | 關閉文件 | `serve.rs` | `tabs.spec.ts` | `worker_messages` |
| `Cancel` | 主行程目前不送；worker 收到也不處理 | `serve.rs` | — | `worker_messages` |
| `Shutdown` | 主行程目前不送（直接結束 worker）；worker 收到就結束 | `serve.rs` | `crates/ipc_contract/src/frame.rs` | `worker_messages` |

### 2.5 編輯（`WorkerEdit`，52 種）

前端送的是 `Edit`，主行程檢查後轉成 `WorkerEdit`。插入的頁面來源與文字方塊的字型子集是主行程留著的，前端不能直接給位元組；註解作者（`author`）僅由主行程依設定填入，前端不得提供。結構不正確的頁碼標籤樹在改動頁面之前由 worker 拒絕（有上限）。

| 編輯 | 主行程的檢查（`Edit::validate`） |
|---|---|
| `RotatePages`、`DeletePages`、`MovePages` | 頁面清單（`check_page_list`）；位置 ≤ `MAX_PAGE_COUNT` |
| `CropPages` | 頁面清單（`check_page_list`）；邊距（`CropMargins::validate`，四邊介於 0 與 `MAX_PAGE_SIDE_PT`、不可全為 0） |
| `InsertBlankPage`、`InsertPages` | 位置 ≤ `MAX_PAGE_COUNT`；`InsertPages` 的來源是 `PrepareSource` 做好的副本 |
| `ReplacePages` | 位置與數量 ≤ `MAX_PAGE_COUNT`，`from` ≤ `to`；來源是 `PrepareSource` 做好的副本；主行程檢查頁數上限 |
| `AddHighlight`、`SetHighlightColor` | 頁碼（`check_annotated_page`）；頁數 ≤ `MAX_HIGHLIGHT_PAGES`；四邊形不得為空、總數 ≤ `MAX_ANNOTATION_QUADS`；顏色是固定的選項 |
| `AddNote`、`AddReply`、`SetNoteText` | 頁碼；位置或目標編號（`in_reply_to != 0`，worker 檢查目標存在且非遮蔽／審閱狀態、深度 < `MAX_REPLY_DEPTH` 64）；文字過 `check_note_text`；`SetNoteText` 修改回覆限無作者或符合目前顯示名稱（ADR 0035） |
| `DeleteAnnotation`、`SetAnnotationRect`、`SetPictureAngle` | 頁碼；矩形（`check_annotation_rect`）；角度（`check_angle`） |
| `SetFieldValue`、`ResetForm`、`FlattenForm` | 頁碼；值過 `check_field_value`；`ResetForm` 讀取的 `/DV` 同樣先經共同檢查 |
| `SetFieldValues` | 表單腳本的結果（#238）：只由主行程從 `RunFieldEvent`／`EnableFormScripts` 的回答或復原日誌產生，前端送來就拒絕；1～`MAX_CHANGED_FIELDS`（1,000）個欄位、不重複、文字合計 ≤ `MAX_CHANGED_FIELDS_BYTES`（1 MiB）；每個值與顯示文字過 `check_field_value`；worker 先檢查全部再寫入，有一個不合就都不寫 |
| `AddRedaction`、`AddRedactionGroup`、`ApplyRedactions` | 頁碼；矩形；一組 ≤ `MAX_REDACTION_GROUP_RECTS` |
| `AddInk` | 頁碼；筆畫不得為空，≤ `MAX_INK_STROKES`；點數 ≤ `MAX_INK_POINTS`；顏色與筆寬是固定的選項 |
| `AddShape`、`SetLineEnds`、`SetShapeStyle`、`SetShapeVertices`、`SetShapeCloudy` | 頁碼；矩形、線段端點或多邊形／折線頂點座標（頂點數 3–`MAX_SHAPE_VERTICES` 或 2–`MAX_SHAPE_VERTICES`，不得相鄰重複）；形狀、箭頭、雲形邊框（僅矩形與多邊形）、顏色與線寬是固定的選項 |
| `AddStamp`、`AddSymbol`、`AddImageStamp` | 頁碼；矩形（每邊至少 `MIN_ANNOTATION_SIDE_PT`、`AddSymbol` 另由 worker 檢查碰得到頁面與單頁上限 `MAX_ANNOTATIONS_PER_PAGE`）；圖章或符號名稱與顏色是固定的選項；圖片是 `PrepareStampImage` 做好的 PNG |
| `SetTextBox`、`PlaceTextBox`、`SetTextBoxCallout` | 頁碼；矩形；樣式（`TextBoxStyle::validate`）；圖說引線（`CalloutLine::validate`，2 或 3 點、座標有限且不超上限、相鄰點不同且在頁面內）；字是 `PrepareTextBox` 做好的模型 |
| `AddBookmark`、`RenameBookmark`、`DeleteBookmark`、`MoveBookmark` | 位置 ≤ `MAX_OUTLINE_ITEMS`；頁碼；標題不得空白、≤ `MAX_TEXT_BYTES`、不含控制字元（`check_clean`） |
| `AddWatermark` | 頁面清單（`check_page_list`）；浮水印內容與選項（`Watermark::validate`）；圖片是 `PrepareStampImage` 做好的 PNG |
| `AddLink`、`SetLinkTarget`、`DeleteLink` | 頁碼；矩形邊長 ≥ `MIN_LINK_SIDE_PT`（4.0 pt）；網址只允許 http、https、mailto 且 ≤ `MAX_TEXT_BYTES`（4096 位元組）、不含控制字元與空白字元（`NewLinkTarget::validate`） |
| `CorrectRecognisedText` | 頁碼；詞索引；原文字與新文字不得空白、≤ `MAX_RECOGNISED_WORD_BYTES`（4096 位元組）、不含控制字元與隱藏格式字元（`check_recognised_word_text`） |
| `EditTextLine` | 頁碼（`check_annotated_page`）；行號；原文字與新文字不得空白、≤ `MAX_EDITABLE_LINE_BYTES`（4096 位元組）、不含控制字元與隱藏格式字元（`check_editable_line_text`）；作者禁止修改時拒絕；字是 `PrepareTextBox` 做好、這份文件留著的模型，或沒有模型（用原字型；掃描行必須有模型）；`ocr_lines` 禁止前端傳入（`InvalidArgument`），僅由主行程以 `GetOcrPageText` 填入並經 `check_ocr_edit_lines` 檢查（非空、≤ `MAX_OCR_EDIT_LINES` 5000 行、總字數 ≤ `MAX_PAGE_TEXT_CHARS`、每行有效座標）且隨編輯留存於歷史與復原日誌（ADR 0037）。掃描行在像素與尺寸上限（≤ `MAX_PIXELS`、`MAX_SIDE`）內解碼並重新編碼為新的間接圖片物件，不原地覆寫共用物件；帶 `ocr_lines` 時另將同頁其餘水平辨識行以共用 `GlyphLessFont` 寫為 `3 Tr` 隱形文字層（不重寫已改行，重播不依賴 worker 記憶體 OCR）並清除該頁記憶體 OCR 快取。worker 移除時每個字形都要是列出的那一個、數量相符，寫完再讀回；改動後的檢查失敗回報內部錯誤，主行程重新開啟文件（docs/architecture/edit-page-text.md） |
| `ImportAnnotations` | 前端僅送主行程保管的 `AnnotationImportId`（確認當時文件編輯計數未變動，作者禁止註解時拒絕）；主行程換成已驗證且準備好字型子集的 `PreparedXfdfAnnotation` 清單（≤ `MAX_SOURCE_ANNOTATIONS`、≤ `MAX_SOURCE_TEXT_BOXES` 個文字方塊、整次日誌大小含字型子集 ≤ `MAX_XFDF_IMPORT_BYTES` 3 MiB 且合入復原日誌 ≤ 4 MiB），由 worker 以應用程式自有的註解建立函式重建外觀，不帶作者、時間、主旨、外觀串流或動作（B5-10、#447、ADR 0033） |
| `ImportFormData` | 前端僅送主行程保管的 `FormDataImportId`（確認當時文件編輯計數未變動，作者禁止填寫表單時拒絕）；主行程換成已驗證的 `PreparedFieldValue` 清單（值過 `check_field_value`、widget 不重複且合計 ≤ `MAX_FORM_IMPORT_WIDGETS`、整次日誌大小 ≤ `MAX_FORM_IMPORT_BYTES` 3 MiB 且合入復原日誌 ≤ 4 MiB）；worker 對照目前的欄位再檢查一次，有一個不合就整次拒絕、不改文件（B9-05、#905、ADR 0042） |
| `AddField`、`UpdateField`、`MoveField`、`DeleteField`、`SetTabOrder` | 頁碼（`check_annotated_page`）、非零 `FieldId`、矩形有限且各邊 ≥ `MIN_FIELD_SIDE_PT`（8 pt）且在頁面內；名稱與匯出值 ≤ `MAX_FIELD_NAME_BYTES`（256 B，非空、不含 `.` 與控制字元、匯出值非 `Off`）、提示 ≤ `MAX_FIELD_TOOLTIP_BYTES`（1,024 B）、`/MaxLen` 1–`MAX_FIELD_MAX_LEN`（16,384）、框線 0–12 pt、字級 0（自動）或 4–144 pt、選項 ≤ `MAX_FIELD_OPTIONS`（1,000）、預設值 ≤ `MAX_FIELD_VALUE_BYTES`（16 KiB）、每頁與 Tab 順序清單 ≤ `MAX_FIELDS_PER_PAGE`（5,000，非空且不重複）。主行程要求作者同時允許 `modify` 與 `annotate`（擁有者密碼開啟時全允許）；worker 拒絕已簽章、含 `/XFA`、重複完整名稱（加入既有選項按鈕群組除外）與壞掉的欄位樹（`/Fields` 非陣列、`/Kids`/`/Parent` 循環）且不動文件。`/DA` 僅由型別化值組出，絕不寫 `/A`、`/AA`、`/JS`、`/CO`、`/XFA`、`/NeedAppearances`、`/RV`、`/DS` 或簽名欄的 `/V`、`/Lock`、`/SV`（B7-05、#687、ADR 0030） |
| `AddFields` | 一次加入 1～`MAX_DETECTED_FIELDS`（200）個欄位（B9-09、#929）：每個同 `AddField` 的檢查，另外只收文字欄位與核取方塊、必須有名稱且彼此不重複、不收預設值；主行程同樣要求 `modify` 與 `annotate`；worker 在第一個變更之前檢查全部欄位、既有名稱與每頁總數，之後的任何錯誤都是 `EditNotVerified`，主行程以原始位元組與先前的編輯重新開啟文件（全部或都不加） |

測試：`documents.rs` 的編輯測試（`annotations_are_added_changed_removed_and_undone_like_any_edit`、`drawings_and_stamps_are_added_moved_removed_and_undone_like_any_annotation` 等）、`ipc_contract` 的驗證測試、worker 的整合測試與上面列的 E2E。fuzz：`edit_document`。

## 3. 主行程自己解析的資料

主行程沒有沙盒，這裡的程式碼出錯（panic、一次配置太多記憶體）時整個 app 會結束。

| 資料 | 從哪裡來 | 怎麼檢查 | 測試 | fuzz |
|---|---|---|---|---|
| `.pfx`、`.p12` | 使用者選的檔案（≤ 1 MiB） | Windows 的 `PFXImportCertStore`，加 `PKCS12_NO_PERSIST_KEY \| PKCS12_ALWAYS_CNG_KSP`：金鑰不存到磁碟、不能匯出。憑證鏈加 `CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL`、`CERT_CHAIN_DISABLE_AUTH_ROOT_AUTO_UPDATE`，不連網（ADR 0020） | `signing.rs` 11 個（`the_test_certificate_signs_two_parts_and_leaves_no_key_behind`、`a_wrong_password_or_a_file_that_is_no_certificate_says_only_that` 等） | 不做：Windows 的程式碼，ADR 0020 接受的設計（§9） |
| `.traineddata` | 使用者匯入（≤ 64 MiB） | `check_language_data`：目錄的項目數 23–64，位移不倒退、不超出檔案，要有 LSTM 模型、字元集與 recoder；第 0 項（語言設定）≤ 4 KiB、每行 ≤ 255 位元組，只接受官方 59 組設定（`tessedit_char_blacklist` 與 `tessedit_load_sublangs` 值不限） | `crates/ipc_contract/src/ocr.rs` 10 個 | `language_data`（#429） |
| 字型 | 使用者匯入（≤ 64 MiB） | 副檔名、大小、`check_import_header`；之後由新的 worker 檢查（`InspectFont`） | `fonts.rs` 15 個（含檔頭與中繼資料的截斷／變異測試） | 檔頭由單元變異測試驗證（#429）；`InspectFont` 有（`text_box_font`，#428） |
| 檢查更新的回覆 | 網路（§5） | ≤ 1 MiB；serde_json；只讀版本號 | `update_check.rs` 7 個（含 `interpret` 的截斷／變異測試） | 由單元變異測試驗證（#429） |
| `settings.json`、`recent.json`、`sensitive.json`、`fonts\metadata.json` | app 資料夾 | 先限制大小（`local_data.rs`：`settings.json` 64 KiB、`recent.json` 512 KiB、`sensitive.json` 2 MiB、`metadata.json` 512 KiB），不是 app 寫的內容就當成沒有 | `local_data.rs`、`settings.rs`、`recent.rs`、`sensitive.rs`、`fonts.rs`（各模組皆有截斷、變異與隨機輸入測試） | 由單元變異測試驗證（#429） |
| 復原日誌 | app 資料夾的 `recovery\`（每個 ≤ 4 MiB） | 當成不可信的資料檢查（含 ADR 0037 例外下 `EditTextLine.ocrLines` 的 `check_ocr_edit_lines` 檢查） | `recovery.rs` 16 個（含截斷、變異、隨機輸入與 `ocrLines` 相容／上限測試） | 由單元變異測試驗證（#429） |
| 文字索引 | app 資料夾的 `index\`（金鑰 ≤ 4 KiB，目錄與文件 ≤ 32 MiB） | AES-256-GCM；金鑰以 DPAPI 保護。不是 app 寫的檔案在解析前就被拒絕 | `text_index.rs` 24 個（`nothing_on_the_disk_can_be_read_without_the_key` 等）、`index_crypto.rs` 3 個 | 不需要（先驗證才解析） |
| 認證管理員裡的密碼 | app 自己寫的項目（`PdfReader/password/v1/<key>`） | 鍵是 worker 從檔案的加密資訊算出的雜湊（`PasswordKey`，ADR 0017）；項目裡沒有檔名、路徑或內容 | `credentials.rs` 7 個 | 不需要 |
| 命令列、第二次啟動的參數 | 其他程式（§8） | `--create-pdf-from` 之前只當成要開啟的檔案路徑；之後只當成建立 PDF 的圖片路徑，逐一檢查為存在的一般檔案與七種圖片副檔名、去重並受 `MAX_CREATE_SOURCES`（200）限制，路徑不傳到前端 | `cli.rs` 8 個、`explorer_create.rs` 5 個 | 不需要 |

## 4. WebView 的權限

| 項目 | 設定 | 檢查 |
|---|---|---|
| capability | `src-tauri/capabilities/main.json`：只給 `main` 視窗；138 個 `allow-*`；沒有 `core:*`、`dialog`、`fs`；沒有 `remote`，外部網頁拿不到 IPC | `check-security-config.mjs`（靜態）；`refused-commands.spec.ts`（#425） |
| CSP | `default-src 'self'`、`script-src 'self'`、`style-src 'self'`、`img-src 'self' data: blob:`、`font-src 'self'`、`connect-src ipc: http://ipc.localhost`、`object-src`／`base-uri`／`form-action`／`frame-src` 都是 `'none'` | `check-security-config.mjs`（正式版與 `vite.config.ts` 的開發用 CSP）；`check-dist.mjs`（建置產物不引用外部資源）；`csp.spec.ts`（#613） |
| 全域 API | `withGlobalTauri: false` | — |
| 開發人員工具 | `tauri` 沒有開 `devtools` 功能，正式版沒有開發人員工具 | 人工檢查（manual-checks §3） |
| WebView2 的參數 | `--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --disable-background-networking --no-proxy-server --disable-component-update` | `network.spec.ts`（#121） |
| 導覽 | 主視窗設定 `on_navigation`（`src-tauri/src/navigation.rs`）：只允許 app 自己的頁面（正式版 `http://tauri.localhost`，debug `http://localhost:1420`），其餘 scheme、外部網域、帶認證或不同 port 一律拒絕 | `navigation.rs` 7 個；`navigation.spec.ts`（#424） |
| 下載 | 主視窗設定 `on_download`，一律回傳 `false`（WebView2 `DownloadStarting` 取消）：頁面無法透過 `<a download>`、`blob:`、`data:` 下載任何檔案 | `navigation.spec.ts`（#424） |
| 新視窗 | 沒有處理函式時，wry 0.57 把 `NewWindowRequested` 設成已處理，不開視窗 | — |
| 剪貼簿 | 頁面可以寫，不能讀 | `clipboard.spec.ts`（#209） |
| 列印 | 頁面的 `window.print` 打開 WebView2 的列印對話框 | `print.spec.ts` |
| 前端程式碼 | 沒有 `innerHTML`、`eval` 與 `<a href>`；ESLint 禁用網路 API；只有 `print/render.ts` 用 `createObjectURL`；`navigator.clipboard.writeText` 只在 `LinkDialogs.tsx` 與 `ReaderShell.tsx` | `pnpm lint` |

## 5. 網路

只有一個地方會連網（ADR 0009，[update-check.md](../architecture/update-check.md)）：

- **在哪裡**：`src-tauri/src/update_check.rs`，主行程，只在使用者按「檢查更新」（`check_for_updates`）時。
- **怎麼連**：WinHTTP，TLS 1.2 或 1.3，固定的 GitHub 網址；不帶 cookie，不做驗證，不跟隨轉址，不保持連線；用 WinHTTP 預設的 proxy 設定；逾時 15 秒。
- **讀什麼**：回覆 ≤ 1 MiB，只讀版本號；同時只跑一個。
- **測試**：`only_the_fixed_address_is_ever_asked`、`one_check_at_a_time` 等 6 個。

其他地方都不連網：

| 位置 | 怎麼做到 | 檢查 |
|---|---|---|
| 主行程（`update_check.rs` 以外） | 執行檔的網路 DLL 只有 `update_check.rs` 用的 `winhttp.dll`（一般與延遲載入的匯入表都檢查） | `binary_imports.rs`（`main_binary_imports_no_network_dll_except_winhttp`） |
| worker | AppContainer 沒有網路的 capability；執行檔不匯入網路 API | `network_is_blocked_even_to_localhost`、`worker_binary_imports_no_networking` |
| WebView | CSP；WebView2 的參數；`on_navigation` 只允許 app 自己的網址，`on_download` 封鎖下載 | `network.spec.ts`（WebView 什麼都不連）、`remote-references.spec.ts`（遠端參照一律不載入，ADR 0022）、`navigation.spec.ts`（#424）、`csp.spec.ts`（#613） |
| 依賴與程式碼 | 不得有 HTTP client、更新器、遙測 | `scripts/ci/check-forbidden.sh`、`scripts/ci/forbidden-patterns.txt`、`cargo deny check` |
| 整個 app | 實際執行時觀察 | [offline-verification.md](offline-verification.md)；manual-checks §1 |

已知限制：匯入表看不到 `LoadLibraryW`／`GetProcAddress` 的動態載入，這部分靠 `forbidden-patterns.txt` 與 review。

## 6. 會寫入的位置

| 位置 | 寫什麼 | 何時 |
|---|---|---|
| app 資料夾 `%LOCALAPPDATA%\io.github.winner0988.pdfreader\`（或 `PDF_READER_DATA_DIR`，§8） | `recent.json`、`settings.json`、`sensitive.json`、`signatures\`（簽名圖片）、`tessdata\`（匯入的語言）、`fonts\` 與 `metadata.json`（匯入的字型）、`recovery\`（復原日誌）、`index\`（文字索引）、`EBWebView\`（WebView2 自己的資料） | 使用時；細節見 [local-data.md](../architecture/local-data.md) |
| AppContainer 的設定檔 `%LOCALAPPDATA%\Packages\pdfreader.worker\`，與 HKCU 裡的對應 | Windows 建立 AppContainer 時寫入 | 第一次啟動 worker；解除安裝時刪除 |
| 使用者選的位置，與旁邊的暫存檔 | 另存、匯出、副本、附件、簽章的副本、建立的 PDF | 使用者在對話框選好之後 |
| 文件自己的檔案 | 存檔、機敏標記 | 使用者存檔或確認標記之後 |
| 批次選的資料夾 | 副本（不重複的新檔名）、報告（`create_new`） | 批次執行時 |
| 附件的 `Zone.Identifier` 資料流 | 標成來自網際網路 | 存附件時 |
| 認證管理員 | `PdfReader/password/v1/<key>` | 使用者要記住密碼時 |
| 剪貼簿 | 複製的文字 | 使用者複製時 |
| worker 執行檔的 ACL | 讓 AppContainer 能執行 | 執行檔在使用者擁有的位置時（例如開發建置）；安裝在 Program Files 時不會發生 |
| `Program Files`、HKLM 的檔案關聯 | 安裝程式（NSIS，per-machine） | 安裝、解除安裝 |

產品程式碼不寫 `%TEMP%`。

## 7. 會啟動的行程

| 行程 | 由誰啟動 | 檢查 |
|---|---|---|
| `pdf_worker.exe` | `crates/sandbox` 的 `Sandboxed::spawn`（`CreateProcessAsUserW`），每個分頁一個，另有 §2.4 的幾種一次性的 worker | §2.1 |
| 預設的瀏覽器或郵件程式 | `src-tauri/src/opener.rs` 的 `ShellExecuteW("open")`，只由 5 個命令觸發：`open_link`、`open_outline_link`、`open_remote_address`（都經過 `links::preview`）、`open_releases_page`（常數）、`open_default_apps_settings`（常數 `ms-settings:`）。網址是 `ShellExecuteW` 唯一的檔案參數，不組命令列 | `links.rs`；`opener.rs` 沒有測試；manual-checks §2 |
| WebView2 的行程 | WebView2 自己 | — |

`taskkill` 只在測試中使用。WebView2 不在時，app 以 `rfd` 顯示訊息方塊，不啟動其他程式。

## 8. 其他程式能影響 app 的方式

| 入口 | 處理方式 | 檢查 |
|---|---|---|
| 命令列 | `src-tauri/src/cli.rs`：跳過 `-` 開頭的參數（`--create-pdf-from` 切換模式），之前交給 `commands::open_paths`（開啟對話框也走這裡），之後交給 `ExplorerCreate` 收集並經 `create_pdf_from_sources` 建立 PDF（檢查存在的一般檔案、七種圖片副檔名、`same_file` 去重與 200 張上限，由另存對話框決定輸出位置） | `cli.rs` 8 個、`explorer_create.rs` 5 個；`open.spec.ts`、`create-from-explorer.spec.ts` |
| 第二次啟動 | `tauri-plugin-single-instance` =2.5.4：mutex、`FindWindowW`、`WM_COPYDATA` 傳來參數與工作目錄，主行程以 `cli::parse(...).resolve_relative(&cwd)` 分別交給 `open_paths` 與 `ExplorerCreate` | `batch.spec.ts`（第二次啟動把檔案交給視窗）、`create-from-explorer.spec.ts` |
| 拖放 | 視窗的拖放事件把每個拖進來的檔案交給 `open_paths`（每個檔案各開一個分頁；非 PDF 或資料夾則顯示錯誤分頁） | manual-checks §3.14（原生 OLE 拖放無法由 Playwright CDP 模擬，見 `docs/architecture/e2e.md`） |
| 檔案關聯 | 安裝程式在 HKLM 登錄 `.pdf` 的開啟命令，並在 `SystemFileAssociations\.<七種圖片副檔名>\shell\PdfReader.CreatePdf` 登錄 `--create-pdf-from "%1"` 右鍵動詞（不改圖片預設程式） | `installer_hooks.rs`；manual-checks §3 |
| `PDF_READER_DATA_DIR` | 是絕對路徑時，取代 app 資料夾；正式版也讀（E2E 用它讓每次執行有自己的資料夾） | §9 |
| WebView2 的環境變數 | `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`、`WEBVIEW2_USER_DATA_FOLDER` 等由 WebView2 自己讀；E2E 用前者打開 `--remote-debugging-port`（`docs/architecture/e2e.md`） | §9；manual-checks §3 |
| 只給測試用的環境變數 | `CI`、`PDF_READER_TEST_CLIPBOARD`、`PDF_READER_TEST_SIGNING` 只在單元測試裡讀 | — |

## 9. 只在畫面上的確認、剩餘風險與已接受的設計

這些不開 Issue：有的是 ADR 已接受的設計，有的是只能記錄、由人工檢查確認的風險。

- **只在 WebView 裡做的確認**：開啟連結前的確認、危險附件的警告、套用遮蔽前的摘要、未存的變更。頁面被注入程式碼時可以略過這些確認，但主行程仍然限制結果：只開 `http`、`https`、`mailto` 的連結，附件只存不開，遮蔽與存檔仍然由使用者的檔案選擇決定。
- **表單腳本的同意**（#238、#908、ADR 0021）：主行程不知道使用者有沒有看過同意的畫面。頁面被注入程式碼時可以自己呼叫 `enable_form_scripts`，但腳本仍然只在沙盒 worker 的副本裡執行，只能改表單欄位的值，沒有網路、檔案或其他動作可用，每次最多 2 秒。
- **IPC 的大小**：主行程不限制一個 IPC 訊息的大小，參數整個解碼後才檢查。被注入的頁面可以送很大的參數讓主行程用掉記憶體；這和它本來就能做的事（例如一直呼叫命令）相比，不會多拿到什麼。
- **沒有用 Tauri 的 Isolation pattern**：靠 CSP、capability 與「前端不碰路徑」。
- **同一個使用者的其他程式**：能用 `WM_COPYDATA`、命令列、`recent.json` 讓 app 開某個檔案，能設環境變數（`PDF_READER_DATA_DIR`、WebView2 的變數，例如打開除錯埠）。這些程式本來就能以同樣的權限做任何事，所以不當成邊界；但 1.0 前要人工確認正常啟動時沒有除錯埠（manual-checks §3）。
- **`recent.json` 等設定檔沒有驗證**：只檢查大小與格式。同上，改得到它的程式已經有使用者的權限。
- **PFX 由 Windows 在主行程解析**（ADR 0020，選項 B）：簽章用的私密金鑰要留在主行程，不交給 worker。
- **不是 LPAC**；執行檔在使用者擁有的位置時改 ACL（§2.1）。
- **`pick_stamp_image` 先開對話框才檢查文件**：文件不能加註解或編輯時，使用者選完圖片才看到錯誤。不影響安全。
- **`Cancel` 與 `Shutdown` 主行程不送**：主行程以結束 worker（Job Object）代替。

## 10. 缺口與 Issue

| 缺口 | Issue | 需要安全審查 |
|---|---|---|
| 已在 #422 修正：請求期限從送出起算、不相符編號與種類不對時終止 worker 並標記 lost，以 fake_worker 測試協定違規（§2.2） | #422 | 是 |
| 匯出純文字能取代文件自己的檔案（§1.8，已於 #423 修復） | #423 | 是（已修復） |
| WebView 的導覽沒有限制（§4，已於 #424 加上 on_navigation 與 on_download） | #424 | 是（已修復） |
| 執行中的 app 會拒絕沒授權的命令（§4） | 已由 #425 補上測試（`refused-commands.spec.ts`） | 否 |
| 已由 #426 拆出 `read_document` 目標完成 fuzz（§2.4） | #426 | 是 |
| fuzz 沒有走到的編輯、存檔、副本（§2.4、§2.5；已由 #427 於 `edit_document` 目標測試） | #427 | 是 |
| 已在 #428 補上：圖章圖片（`PrepareStampImage`，新目標 `stamp_image`）與匯入字型（`InspectFont`，併入 `text_box_font`）的 fuzz（§2.4） | #428 | 是 |
| 主行程自己解析的資料沒有 fuzz（§3；已由 #429 補上 language_data fuzz 目標與主行程解析器變異測試） | #429 | 是 |
| OCR 的語言資料與掃描頁沒有 fuzz（§2.3、§2.4） | 已由 #431 補上目標（`ocr`） | 是 |
| `retry_open`、`cancel` 在主行程這一側沒有測試（§1.1、§1.2；主行程已有單元測試，`Exports::cancel` 僅有 E2E；E2E 由 #432 與 #495 於 `retry-open-and-cancel.spec.ts` 測試） | #432、#495 | 否 |
| 拖放開檔列入人工檢查（manual-checks §3.14），`commands.rs` 註解已更正（§8） | #436（已完成） | 否 |
| 這份清單與程式碼一致的 CI 檢查 | 已由 #430 實作（`check-security-config.mjs`） | 是 |
