# PDF 無障礙檢查架構（B8-04，#834）

本文件說明唯讀 PDF 無障礙檢查的設計、十項自動檢查的判定條件、走訪上限與防循環機制、隱私邊界及驗證方式。

## 目標與範圍

- **只讀不改**：檢查 worker 記憶體中目前開啟的文件（包含尚未存檔的編輯），不修改任何 PDF 物件、不寫入檔案、不觸發主動內容或表單腳本。
- **不含文件內容**：回傳給主行程與前端的 `AccessibilityReport` 僅含每項的狀態（`pass`／`fail`／`notApplicable`／`unchecked`）、數量與受限的 0-based 頁碼清單，**絕不回傳**文件標題、替代文字、語言代碼、欄位名稱或頁面文字。
- **不在第一版範圍**：不自動修復問題、不做完整 PDF/UA Matterhorn 驗證；閱讀順序、色彩對比與替代文字／標題語意是否恰當在對話框與使用手冊中標註「需要人工檢查」。

## 十項自動檢查

實作於 `crates/pdf_worker/src/engine/accessibility.rs`（`PdfDocument::accessibility_check`）：

| # | 識別碼 | 項目 | 判定方式 | `notApplicable` 條件 |
|---|---|---|---|---|
| 1 | `tagged` | 有標籤（Tagged PDF） | 目錄有 `/StructTreeRoot` 字典，且 `/MarkInfo /Marked` 為 `true` | — |
| 2 | `title` | 文件標題 | `/ViewerPreferences /DisplayDocTitle` 為 `true`，且 Info `/Title` 或 XMP `/Metadata` 中的 `dc:title`（元素或屬性）為非空白文字 | — |
| 3 | `language` | 文件語言 | 目錄 `/Lang` 為非空白字串 | — |
| 4 | `extractableText` | 文字可以擷取 | 逐頁呼叫與 OCR 相同的 `PdfDocument::is_scan_page`（無文字且圖片覆蓋率 ≥ 50%），列出掃描頁頁碼 | — |
| 5 | `figureAltText` | 圖片的替代文字 | 走訪 `/StructTreeRoot /K`（支援 `/RoleMap` 對應），統計 `/Figure` 元素缺少非空白 `/Alt` 且缺少非空白 `/ActualText` 的數量與已知頁碼（依元素或祖先 `/Pg`，或直接 `/K` 子項 `/MCR`／`/OBJR` 的 `/Pg`） | 無 `/StructTreeRoot` 或無 `/Figure` |
| 6 | `bookmarks` | 書籤（目錄） | 目錄 `/Outlines /First` 為字典；超過 20 頁且沒有書籤時沒通過 | ≤ 20 頁且沒有書籤 |
| 7 | `permissions` | 無障礙擷取權限 | 檢查加密字典 `/Encrypt /P` 的第 10 位元（1-based，`1 << 9`；修訂版 < 3 同時檢查第 5 位元 `1 << 4`），不受是否以權限密碼開啟影響；未加密文件通過 | — |
| 8 | `formFieldDescriptions` | 表單欄位的說明 | 掃描各頁 `/Annots` 的非隱藏 `/Widget` 及 `/AcroForm /Fields` 未重複的葉欄位，檢查自身或 `/Parent` 鏈是否具有非空白 `/TU`，列出缺少數量與頁碼 | 文件沒有可見表單欄位 |
| 9 | `tabOrder` | Tab 順序 | 含有至少一個註解或表單欄位的頁面，檢查頁面 `/Tabs` 是否為 `/S` | 沒有任何頁面含註解或欄位 |
| 10 | `tableHeaders` | 表格的表頭 | 走訪 `/StructTreeRoot /K`（支援 `/RoleMap`），檢查每個 `/Table` 元素底下（巢狀表格各自計算）是否包含至少一個 `/TH` 後代，列出無表頭的表格數量與已知頁碼 | 無 `/StructTreeRoot` 或無 `/Table` |

## 走訪上限與防循環

走訪 `/StructTreeRoot` 採用與 `crates/pdf_worker/src/engine/redaction_alt_text.rs`（#809）一致的明確堆疊（不遞迴）、間接物件 `visited` 集合防循環及相同上限，並為每項耗時檢查加上時間預算：

| 常數 | 位置 | 數值 | 說明 |
|---|---|---|---|
| `ACCESSIBILITY_CHECK_COUNT` | `crates/ipc_contract/src/limits.rs` | `10` | 固定檢查項目數 |
| `MAX_ACCESSIBILITY_PAGES` | `crates/ipc_contract/src/limits.rs` | `100` | 每項最多列出的相異 0-based 頁碼數；超出設 `pages_truncated = true`，仍繼續累計 `count` |
| `MAX_STRUCT_TREE_DEPTH` | 共用 `redaction_alt_text.rs` | `64` | 結構樹最大深度 |
| `MAX_STRUCT_TREE_NODES` | 共用 `redaction_alt_text.rs` | `100_000` | 結構樹最多走訪元素數 |
| `MAX_STRUCT_TREE_ITEMS` | 共用 `redaction_alt_text.rs` | `1_000_000` | 結構樹 `/K` 最多檢視項目數 |
| `MAX_ROLE_MAP_DEPTH` | `accessibility.rs` | `16` | `/RoleMap` 鏈解析上限（並防循環） |
| `MAX_FIELD_PARENT_DEPTH` | `accessibility.rs` | `64` | 表單欄位 `/Parent` 鏈上限（並防循環） |
| `MAX_ANNOTS_PER_PAGE` | `accessibility.rs` | `10_000` | 單頁 `/Annots` 陣列上限 |
| `MAX_TOTAL_ANNOTS` | `accessibility.rs` | `200_000` | 全文件 `/Annots` 累計上限 |
| `MAX_ACROFORM_DEPTH` / `NODES` / `ITEMS` | `accessibility.rs` | `64` / `100_000` / `500_000` | `/AcroForm /Fields` 走訪上限 |
| `MAX_XMP_BYTES` | `accessibility.rs` | `2 MiB` | XMP `/Metadata` 串流讀取上限 |
| `MAX_CHECK_TIME_MILLIS` | `accessibility.rs` | `4_000` ms | 單一耗時檢查的時間預算（避免超過 worker 30 秒逾時） |

超過任一上限或讀取錯誤時，**僅將該檢查（或共用結構樹走訪的第 5、10 項）標為 `unchecked`（無法檢查）**，其餘項目仍完成檢查並正常回傳。

## IPC 與安全邊界

- **Worker 請求／回應**：`WorkerRequest::CheckAccessibility { request, doc }` → `WorkerResponse::AccessibilityReport { request, report }`。
- **主行程命令**：`check_accessibility(doc: DocumentId) -> AccessibilityReport`；權限 `allow-check-accessibility` 登錄於 `src-tauri/build.rs`、`src-tauri/allowed-permissions.json` 與 `src-tauri/capabilities/main.json`。
- **主行程驗證**：
  1. `AccessibilityReport::validate`（`crates/ipc_contract/src/validate.rs`）驗證正好 10 項且 ID 不重複、每項 `pages.len() <= MAX_ACCESSIBILITY_PAGES`、頁碼嚴格遞增且 `< MAX_PAGE_COUNT`、非 `fail` 狀態時 `count == 0` 且無頁碼、`fail` 時 `count > 0` 且 `pages.len() <= count`、`pages_truncated` 只在達上限時為 `true`。
  2. `Documents::check_accessibility`（`src-tauri/src/documents.rs`）額外檢查所有回報頁碼皆 `< document.info.page_count`，超出即視為協定違規並重啟 worker。
- **Fuzz**：`fuzz/fuzz_targets/read_document.rs` 直接呼叫 `document.accessibility_check()`；`crates/ipc_contract/src/bin/fuzz_seeds.rs` 包含請求與回應的 seed。

## 測試

- **Worker 單元測試**（`crates/pdf_worker/src/engine/accessibility.rs`）：涵蓋十項各自的通過與沒通過、`/ActualText` 通過第 5 項、`/RoleMap`、循環結構樹由 `visited` 正常結束、超出深度上限僅影響結構樹檢查、頁碼截斷、未存檔記憶體編輯即時反映、不含文件內容與不修改存檔位元組。
- **語料樣本與整合測試**（`tests/corpus/generate.py`、`crates/pdf_worker/tests/accessibility.rs`）：`benign/accessibility-pass.pdf`（十項全過）與 `benign/accessibility-fail-restricted.pdf`（十項全沒過並驗證精確數量與頁碼），含真實沙盒 worker 測試。
- **IPC 驗證測試**（`crates/ipc_contract/src/validate.rs`）：`accessibility_report_validates_bounds_and_invariants`。
- **前端測試與 E2E**（`src/features/accessibility/AccessibilityCheckDialog.test.tsx`、`tests/e2e/accessibility-check.spec.ts`）：對話框各狀態顯示、鍵盤操作跳頁、axe 無障礙檢查與端對端跳頁驗證。
