# IPC 合約 v0

前端（WebView）、主行程（Tauri／Rust）與 `pdf_worker` 之間所有跨行程訊息的規格。對應工作卡 MVP-02、ADR 0008。

**唯一定義處是 `crates/ipc_contract`**：Rust 型別就是規格，前端的 TypeScript 型別由它產生（`src/ipc/generated/contract.ts`）。本文件說明設計理由與規則；若與程式碼不一致，以程式碼為準並修正本文件。

## 行程模型與信任邊界

```mermaid
flowchart LR
  subgraph W[WebView（前端）]
    UI[React UI]
  end
  subgraph M[主行程（Tauri／Rust）]
    CMD[Tauri 命令]
    MGR[worker 管理器]
    FS[檔案存取<br/>原生對話框]
  end
  subgraph P[pdf_worker（低權限子行程）]
    MU[MuPDF]
  end
  UI -- "JSON 命令／事件／頻道<br/>只有文件代號，沒有路徑" --> CMD
  CMD -- "raw bytes（頁面影像）" --> UI
  CMD --> MGR
  FS -- "唯讀檔案 handle" --> MGR
  MGR -- "postcard frame（stdin）" --> MU
  MU -- "postcard frame（stdout）<br/>一律視為不可信" --> MGR
```

| 信任區 | 可以做 | 不可以做 |
|---|---|---|
| WebView | 顯示、互動、呼叫下表的命令 | 取得檔案路徑、讀檔、連網、直接開啟 URL |
| 主行程 | 取得使用者授權的檔案、驗證所有輸入、協調 worker | 自行解析 PDF |
| `pdf_worker` | 解析與渲染已交付的文件 | 開啟任意路徑、連網、產生子行程 |

## 前端 ↔ 主行程

前端呼叫 Tauri 命令，參數與回傳值為 camelCase JSON；型別見 `src/ipc/generated/contract.ts`。命令失敗時一律以 `IpcError` 拒絕。

| 命令 | 參數 | 回傳 | 可取消 | 實作卡 |
|---|---|---|---|---|
| `subscribe_open_events` | `{ onEvent: Channel<OpenEvent> }` | 無（事件走頻道，見下節） | 否 | MVP-06 |
| `open_document_dialog` | 無 | `boolean`：`false` 表示使用者取消（或已有對話框開著）；可以選多個檔案，每個一個分頁，結果走開檔頻道。選的檔案不會加進 Windows 的「最近使用的項目」 | 否 | MVP-06、14、#86 |
| `retry_open` | `{ tab: TabId }` | 無（在同一個分頁重新開啟開檔失敗的檔案，結果走開檔頻道） | 否 | MVP-06、14 |
| `pick_pages_source` | `{ doc: DocumentId }`（不含路徑：主行程顯示開啟對話框；作者不允許變更頁面時先拒絕，不問使用者） | `PagesSource`（`source`、`pages`）或 `null`（使用者關閉了對話框）；檔案在主行程以唯讀開啟、交給文件自己的 worker，做出乾淨的副本，由主行程保管；加密的檔案回 `encrypted`，`unlock_pages_source` 給密碼；作者不允許取出頁面回 `notAllowed`（B2-06，見 [merge.md](merge.md)） | 否 | B2-06 |
| `unlock_pages_source` | `{ args: UnlockSourceArgs }`：`doc` 與 `password` | `PagesSource`；對剛才選的加密檔案試這個密碼（路徑只在主行程）；密碼不對回 `encrypted`，檔案繼續等；沒有檔案在等回 `invalidArgument` | 否 | B2-06 |
| `unlock_tab` | `{ args: UnlockArgs }`：`tab`、`password` 與 `remember` | `UnlockOutcome`：`notRemembered`（要求記住卻沒記住的原因，否則 `null`）；以密碼在新的 worker 開啟這個分頁的加密檔案，結果走開檔頻道（見 [encryption.md](encryption.md)）。`remember` 為真時，密碼打開了文件之後才存進 Windows 認證管理員 | 否 | MVP-16、B2-25 |
| `forget_password` | `{ tab }` | 無；忘記這份文件記住的密碼，文件的新狀態（`passwordRemembered: false`）走開檔頻道。只有開著的文件 | 否 | B2-25 |
| `forget_all_passwords` | 無 | `number`：忘記了幾個；開著的文件收到新狀態。認證管理員出錯回 `credentialsUnavailable` | 否 | B2-25 |
| `get_remembered_passwords` | 無 | `RememberedPasswords`：`count` 與 `limit`（256）；沒有逐項列表，沒有鍵與密碼 | 否 | B2-25 |
| `close_tab` | `{ tab: TabId }` | 無；分頁的 worker 結束，主行程忘記它的路徑 | 否 | MVP-14 |
| `set_active_tab` | `{ tab: TabId \| null }` | 無；主行程以它記錄的檔名設定視窗標題 | 否 | MVP-14 |
| `render_page` | `{ args: RenderPageArgs }` | `ArrayBuffer`（見「頁面影像」） | 是 | MVP-07 |
| `get_outline` | `{ doc: DocumentId }` | `OutlineResult` | 否 | MVP-09 |
| `get_page_links` | `{ doc: DocumentId, pageIndex: number }` | `PageLink[]` | 否 | MVP-12 |
| `get_page_fields` | `{ doc: DocumentId, pageIndex: number }` | `FormField[]`：`id`、`group`、`kind`（`text`／`checkbox`／`radio`／`combo`／`list`）、`rect`、`label`、`value`、`shown`（表單腳本要它顯示的文字，沒有時是 `null`）、`onValue`、`options`、旗標（`readOnly`、`required`、`multiline`、`password`、`editable`、`multiSelect`）、`maxLen`、`hasScript`；不含隱藏的欄位、按鈕與簽章欄位，最多 `LIMITS.maxFieldsPerPage`（見 [forms.md](forms.md)） | 否 | B2-09 |
| `get_form_scripts` | `{ doc: DocumentId }` | `FormScripts`：`state`（`none`／`off`／`tooLarge`／`notAllowed`／`on`／`stopped`）、`fields`（有腳本的欄位）、`calculates`。不執行任何東西（見 [forms.md](forms.md#表單腳本b3-07238)） | 否 | B3-07 |
| `enable_form_scripts` | `{ args: EnableFormScriptsArgs }`：`doc` | `[FormScriptOutcome, OpenEvent \| null]`：文件有改變時才有 `OpenEvent`。只在使用者同意後呼叫 | 否 | B3-07 |
| `run_field_event` | `{ args: FieldEventArgs }`：`doc`、`page`、`field`、`event`（`keystroke { value, change, selStart, selEnd }`、`commit { value }`；選取範圍以 UTF-16 單位計） | 同上。`FormScriptOutcome`：`done { accepted, keystroke, changedFields, blockedActions }`、`stopped { reason }`、`tooManyChanges { blockedActions }`、`notEnabled` | 否 | B3-07 |
| `get_redaction_summary` | `{ doc: DocumentId }` | `RedactionSummary`（`marks`、`pages`、`annotations`、`fields`）：套用遮蔽標記時，除了範圍內的內容，還會一併刪除幾個註解與表單欄位；由文件的 worker 依目前的文件計算，見 [redaction.md](redaction.md) | 否 | B2-19 |
| `get_signatures` | `{ doc: DocumentId }` | `SignatureReport`：`signatures`（每個有簽章的簽章欄位一筆：`status`〔`valid`／`changedAfterSigning`／`invalid`／`unverifiable`〕、`signerTrusted`、`reason`、`fieldName`、`signer`、`claimedTime`、`certification`）、`truncated`（超過 `MAX_SIGNATURES` 個欄位）與 `hasDocMdp`（Catalog 已有 `/Perms /DocMDP`）；在該文件的 worker 離線驗證，見 [signatures.md](signatures.md) | 否 | B2-14、B9-03 |
| `get_page_annotations` | `{ doc: DocumentId, pageIndex: number }` | `PageAnnotation[]`：`id`（文件中的物件編號）、`kind`（`highlight`／`underline`／`strikeOut`／`squiggly`／`note`／`ink`／`stamp`／`textBox`／`rectangle`／`ellipse`／`line`／`arrow`／`polygon`／`polyLine`／`redaction`／`other`）、`rect`、`color`（螢光筆的四種顏色之一，或 `null`）、`text`（附註的文字，已清理）、`picture`、`lineEnds`、`vertices`（多邊形／折線頂點）、`shapeCloudy`（雲形邊框）、`shapeColor`、`shapeWidth`、`callout`（圖說引線與箭頭，選填）；不含連結、表單欄位與彈出視窗，最多 `LIMITS.maxAnnotationsPerPage`（見 [annotations.md](annotations.md)） | 否 | B2-07 |
| `get_page_text` | `{ doc: DocumentId, pageIndex: number }` | `PageText`：每一行的文字、四邊形與字元位置（見 [text-selection.md](text-selection.md)） | 否 | MVP-15 |
| `describe_link` | `{ args: LinkArgs }`（`{ doc, link: LinkId }`，其他欄位一律拒絕） | `LinkPreview`：原始 URI、實際開啟的 ASCII 形式、主機（Unicode）與 punycode | 否 | MVP-12 |
| `open_link` | `{ args: LinkArgs }` | 無；主行程從 worker 重新取得該連結、再次檢查後交給系統 | 否 | MVP-12 |
| `describe_outline_link` | `{ args: OutlineLinkArgs }`（`{ doc, item }`：目錄中的位置，其他欄位一律拒絕） | `LinkPreview` | 否 | #49 |
| `open_outline_link` | `{ args: OutlineLinkArgs }` | 無；主行程從 worker 重新取得目錄、再次檢查後交給系統 | 否 | #49 |
| `describe_remote_address` | `{ args: RemoteAddressArgs }`（`{ doc, index }`：`DocumentInfo.security.remoteAddresses` 中的位置，其他欄位一律拒絕） | `LinkPreview`；只有 `http`／`https` | 否 | B3-08 |
| `open_remote_address` | `{ args: RemoteAddressArgs }` | 無；主行程從交給前端的報告取出網址、再次檢查後交給系統的瀏覽器。app 不載入它（ADR 0022） | 否 | B3-08 |
| `search` | `{ args: SearchArgs, onEvent: Channel<SearchEvent> }` | 無（結果走頻道：`hits`、`progress`，最後一個 `done`，含 `noTextLayer`）；以 `cancel(args.request)` 取消 | 是 | MVP-10 |
| `cancel` | `{ request: RequestId }` | 無（只取消還在佇列中的請求，見 [rendering.md](rendering.md#取消)） | — | MVP-07 |
| `get_recent_files` | 無 | `RecentFile[]`：`id` 與 `displayName`，最新的在前，最多 `LIMITS.maxRecentFiles`（20）筆；路徑留在主行程（見 [recent-files.md](recent-files.md)） | 否 | #73 |
| `open_recent_file` | `{ id: RecentId }` | 無；主行程以新分頁開啟，結果走開檔頻道。檔案已經不在時從清單移除並回傳 `unreadable` | 否 | #73 |
| `remove_recent_file` | `{ id: RecentId }` | `RecentFile[]`：移除後的清單 | 否 | #73 |
| `clear_recent_files` | 無 | 無；「不記錄此檔案」的選擇保留；一併刪除沒有分頁使用的復原日誌（B2-13）與本機全文索引（B3-21） | 否 | #73 |
| `get_file_recording` | `{ doc: DocumentId }` | `boolean`：這份文件的檔案可不可以記錄（「不記錄此檔案」沒有勾選） | 否 | #73 |
| `set_file_recording` | `{ args: FileRecordingArgs }`（`{ doc, record }`，其他欄位一律拒絕） | 無；不記錄時從清單移除並記下加鹽的雜湊值，也立即從本機全文索引刪除（B3-21） | 否 | #73 |
| `clear_recent_exclusions` | 無 | 無；忘記「不記錄此檔案」的選擇 | 否 | B2-12 |
| `check_sensitive_mark` | `{ doc }` | `MarkCheck`：寫入（或取出）機敏標記會怎樣：`ready`、`needsPassword`（加密，需要權限密碼）、`signed`、`readOnly`、`unsaved`、`changedOnDisk`（ADR 0010，見 [sensitive-files.md](sensitive-files.md)） | 否 | B3-05 |
| `set_sensitive` | `{ args: SensitiveArgs }`（`{ doc, sensitive, password }`，其他欄位一律拒絕；沒有路徑，也沒有識別碼：主行程產生） | 無；文件自己的 worker 以增量更新把文件識別碼寫進檔案（或取出），經暫存檔取代原檔；文件的新狀態（`sensitive`）走開檔頻道。已簽章回 `signed`，加密檔案沒有權限密碼回 `encrypted`／`notAllowed`，有未儲存的變更回 `invalidArgument` | 否 | B3-05 |
| `get_sensitive_files` | 無 | `SensitiveFile[]`（`id`、`displayName`、`open`）：在這台電腦上標記的檔案，只有檔名（最多 `LIMITS.maxSensitiveFiles` 筆） | 否 | B3-05 |
| `remove_sensitive_file` | `{ id: SensitiveId }` | 新的清單；檔案本身的標記不變 | 否 | B3-05 |
| `copy_protected_text` | `{ text }`（最多 `LIMITS.maxClipboardTextBytes`，不含 NUL） | 無；主行程以 Win32 剪貼簿寫入文字，並帶 `CanIncludeInClipboardHistory`＝0、`CanUploadToCloudClipboard`＝0、`ExcludeClipboardContentFromMonitorProcessing`。不讀剪貼簿；剪貼簿被占用回 `fileInUse` | 否 | B3-05 |
| `get_settings` | 無 | `Settings`：`theme`（`system`／`light`／`dark`）、`recordRecentFiles`（見 [local-data.md](local-data.md)）、`ocrAuto`（開啟文件時自動辨識掃描頁的文字）、`ocrLanguage`（辨識用的語言代碼，`null` 表示由 app 依介面語言決定，見 [ocr.md](ocr.md)）、`textIndex`（本機全文索引，見 [text-index.md](text-index.md)） | 否 | B2-12、B2-10、B3-21 |
| `set_settings` | `{ settings: Settings }`（完整的一組，其他欄位一律拒絕） | 無；立即套用並寫入 `settings.json`，寫不進去時回傳 `unreadable`（仍然套用）；關閉最近開啟的檔案時一併清除清單；關閉 `textIndex` 或最近開啟的檔案時刪除本機全文索引，開啟時把開著的文件加入 | 否 | B2-12、B3-21 |
| `export_pages` | `{ args: ExportArgs, onEvent: Channel<ExportEvent> }`：`request`、`doc`、`pages`（最多 `LIMITS.maxExportPages`）、`format`（`text`；`docx`，B3-02；`markdown` 與 `recognise`，#855；`png`／`jpg` 與 `dpi`；`pdf`；`pdfEvery` 與 `count`，B2-06）；`pdf` 與 `pdfEvery` 的 `pages` 可以到 `LIMITS.maxPageCount`，`pdfEvery` 最多 `LIMITS.maxSplitFiles` 個檔案；不含路徑，其他欄位一律拒絕 | `ExportDone`（`scansNotRecognised`：Markdown 中沒有辨識出文字的掃描頁數，其他格式為 0）；`null` 表示使用者關閉了系統的對話框；進度走頻道；以 `cancel(args.request)` 停止。作者禁止複製時拒絕（見 [export.md](export.md)） | 是 | B2-04 |
| `apply_edit` | `{ args: EditArgs }`：`doc`、`edit`（`Edit`：`rotatePages { pages, by }`、`deletePages { pages }`、`movePages { pages, before }`、`insertBlankPage { at, like }`，見 [page-management.md](page-management.md)；註解：`addHighlight { marks, color }`（`marks`：每頁的 `{ page, quads }`）、`addNote { page, at, text }`、`deleteAnnotation { page, annotation }`、`setHighlightColor { page, annotation, color }`、`setNoteText { page, annotation, text }`、`addInk { page, strokes, color, width }`、`addShape { page, shape, color, width }`、`setLineEnds { page, annotation, from, to }`、`setShapeStyle { page, annotation, color, width }`、`setShapeVertices { page, annotation, vertices }`、`setShapeCloudy { page, annotation, cloudy }`、`addStamp { page, rect, stamp }`、`addImageStamp { page, rect, image }`、`addTextBox { page, rect, model, style, callout? }`、`setTextBox { page, annotation, model, style, rect? }`（`rect` 選填，隨文字自動長高時與文字／樣式合併為單一編輯，見 [text-box-engine.md](text-box-engine.md) 與 #719）、`setTextBoxCallout { page, annotation, callout }`（加上、調整或移除文字方塊圖說引線，#745）、`setAnnotationRect { page, annotation, rect }`、`setPictureAngle { page, annotation, degrees }`，見 [annotations.md](annotations.md)）；表單：`setFieldValue { page, field, value }`、`flattenForm`，見 [forms.md](forms.md)；安全遮蔽：`addRedaction { page, rect }`、`addRedactionGroup { page, rects }`、`applyRedactions`，見 [redaction.md](redaction.md)；其他欄位一律拒絕 | 無；文件換新的 `DocumentId`，分頁的新狀態（`opened`，`unsaved: true`）走開檔頻道。作者禁止時拒絕（見 [saving.md](saving.md)） | 否 | B2-02、B2-05 |
| `undo_edit` | `{ args: UndoArgs }`：`doc`、`password`（以密碼開啟的文件才需要，否則 `null`；驗證同 `unlock_tab`；其他欄位一律拒絕） | 無；復原最後一個編輯，文件換新的 `DocumentId`，分頁的新狀態走開檔頻道。沒有可復原的編輯時拒絕；以密碼開啟的文件沒有帶密碼或密碼錯誤時回 `encrypted`（見 [page-management.md](page-management.md)） | 否 | B2-05 |
| `redo_edit` | `{ doc: DocumentId }` | 無；重做最後一個復原掉的編輯，不需要密碼，其餘同 `undo_edit` | 否 | B2-05 |
| `recover_edits` | `{ doc: DocumentId }` | 無；重新套用上一次執行留下的編輯（`recovery` 為 `available` 時），文件換新的 `DocumentId`，分頁的新狀態走開檔頻道。文件已有自己的編輯、或沒有可還原的編輯時回 `invalidArgument`（見 [crash-recovery.md](crash-recovery.md)） | 否 | B2-13 |
| `discard_recovered_edits` | `{ doc: DocumentId }` | 無；刪除上一次執行留下的復原日誌，分頁的新狀態（`recovery: none`）走開檔頻道 | 否 | B2-13 |
| `save_document` | `{ doc: DocumentId }` | `SaveResult`（`incremental`；`redaction`：套用過安全遮蔽時，寫出的檔案重新讀過的結果 `{ places }`，否則 `null`，見 [redaction.md](redaction.md)）；分頁的新狀態走開檔頻道。檔案在開啟後被改過時回 `changedOnDisk` | 否 | B2-02 |
| `save_document_as` | `{ doc: DocumentId }`（不含路徑：主行程顯示另存對話框） | `SaveResult \| null`：`null` 表示使用者關閉了對話框；之後分頁指向新檔 | 否 | B2-02 |
| `close_window` | `{ discard: boolean }` | 無；有未儲存的文件時，只有 `discard: true` 才關閉 | 否 | B2-02 |
| `create_pdf` | 無（不含路徑：主行程顯示開啟對話框選來源檔——圖片可多選，其他種類一次一個，種類由副檔名決定——再顯示另存對話框，來源檔由主行程開啟並交給這次專用的 worker；同一時間只有一次，進行中再呼叫回 `null`） | `CreateResult`（`pages`、`kind`：`image`、`html`、`text`、`epub`、`xps`、`svg`、`docx`、`xlsx`、`pptx`）或 `null`（使用者關閉了任一個對話框）；新的 PDF 同時在新分頁開啟。副檔名不支援、不能一起的檔案、檔案不能讀取或太大、來源檔打不開或不是它說的格式（`corrupted`）、超過上限（`limitExceeded`）時拒絕，沒有留下檔案。見 [create-pdf.md](create-pdf.md) | 否 | B3-03 |
| `pick_stamp_image` | `{ doc: DocumentId }`（不含路徑：主行程顯示開啟對話框，檔案由主行程開啟並交給文件自己的 worker） | `StampImageInfo`（`image`、`width`、`height`）或 `null`（使用者關閉了對話框）。圖片只留下像素，見 [annotations.md](annotations.md)；作者禁止註解、圖片不能用、太大時拒絕 | 否 | B2-08 |
| `prepare_text_box` | `{ args: PrepareTextBoxArgs }`：`doc`、`text`、`font`（`get_fonts` 清單裡的字型代號）；其他欄位一律拒絕。文字不可全是空白，最多 `LIMITS.maxTextBoxBytes`（4,096 bytes），除了換行不能有控制字元與看不見的格式字元 | `PreparedTextBox`：`model`（`TextBoxModelId`，給 `addTextBox`／`setTextBox` 用）、`viewOnly`（字型只能檢視與列印）與 `lineStep`（千分之一 em 的行距，讓頁面內打字的行高與 worker 一致，#719）。主行程用字型代號讀字型檔（前端拿不到路徑與位元組），交給文件自己的 worker 準備，只保管那份幾 KB 的子集模型。字型不能用、缺字、需要字形變化的文字、字型已不在，各有自己的錯誤碼（`fontInvalid`、`fontNotTrueType`、`fontVariable`、`fontColour`、`fontNotEmbeddable`、`fontMissingGlyphs`、`textNotSupported`、`fontUnavailable`）；作者不允許註解時 `invalidArgument` |
| `get_text_box` | `{ doc, pageIndex, annotation }`：頁碼要在文件裡 | `TextBoxInfo`：`text`、`font`（Windows 叫它的名字，字型可能已不在這台電腦）、`style`（大小、顏色、對齊）、`viewOnly`、`overflow`（放不下）與 `lineStep`（千分之一 em 的行距，#719）。由文件自己的 worker 從檔案讀出（方塊的私有記號裡有整個模型），不需要字型；用來填入頁面內編輯器與浮動格式工具列。不是 app 做的文字方塊時 `invalidArgument` |
| `run_batch` | `{ args: BatchArgs, onEvent: Channel<BatchEvent> }`：`request`、`operation`（`removeMetadata`、`removeExif`；`encrypt` 帶 `openPassword`、`permissionsPassword`、`restrictions`，規則同 `encrypt_copy`；`watermark` 帶 `watermark`；`compressImages` 帶 `quality` 與 `maxSide`，規則同 `compress_images`；`sanitize` 帶 `options`，規則同 `sanitize_copy`；`pageMarks` 帶 `marks`，規則同 `page_marks_copy`，B3-19；`searchableCopy` 帶 `language`（已安裝的語言代碼或 `null` 表示照設定），B8-03）；其他欄位一律拒絕，有欄位的操作裡多的欄位也是。**沒有路徑**：主行程顯示選檔（多選 PDF，最多 `LIMITS.maxBatchFiles`）與資料夾對話框 | `BatchReport`（`done`、`failed`、`skipped`）或 `null`（使用者關閉了對話框）；頻道先送 `started { files }`（檔名），再為每個檔案送 `file { index, outcome }`（`done { output, bates }`、`failed { error }`、`skipped`）。`cancel(request)` 在下一個檔案（或批次 OCR 的下一頁）之前停止。見 [batch.md](batch.md) | 否 | B3-04 |
| `encrypt_copy` | `{ args: EncryptArgs }`：`doc`、`openPassword`、`permissionsPassword`（都可以是 `null`）、`restrictions`（`print`、`copy`、`modify`）；其他欄位一律拒絕。**沒有路徑**：主行程顯示另存對話框，不能選原檔 | `boolean`：`false` 表示使用者關閉了對話框；文件已加密、有數位簽章、參數不合規則時是錯誤。見 [encrypt-copy.md](encrypt-copy.md) | 否 | B2-15 |
| `decrypt_copy` | `{ args: DecryptArgs }`：`doc`、`password`；其他欄位一律拒絕。**沒有路徑**：主行程顯示另存對話框，不能選原檔 | `boolean`：`false` 表示使用者關閉了對話框；文件未加密、密碼不正確、受限但非權限密碼、有數位簽章、參數不合規則時是錯誤。見 [decrypt-copy.md](decrypt-copy.md) | 否 | #586 |
| `compress_images` | `{ args: CompressArgs }`：`doc`、`quality`（`high`、`medium`、`low`）、`maxSide`（`null` 或 256 到 16,384 的像素數）；其他欄位一律拒絕。**沒有路徑**：主行程顯示另存對話框，不能選原檔 | `CompressResult \| null`：`null` 表示使用者關閉了對話框；否則 `before`（不換圖片時副本的位元組數）、`after`（副本的位元組數）、`images`（文件的圖片數）、`changed`（重新編碼的張數）、`partial`（時間不夠，剩下的原樣）。文件已加密或有數位簽章、參數不合規則時是錯誤。見 [compress-images.md](compress-images.md) | 否 | B3-01 |
| `check_signing` | `{ doc: DocumentId }` | `SignCheck`（以 `kind` 區分）：`{ kind: "ready", fields, cannotCertify }`（`fields` 是文件裡尚未簽署的空白簽章欄位，最多 100 個：`field`、`name`、`pageIndex`、`visible`、`problem`〔`null` 表示可以簽，否則為 `fieldLock`／`seedValue`／`multipleWidgets`〕；`cannotCertify` 為 `null` 表示也可建立認證簽章，否則為 `alreadySigned`〔已有簽過的欄位〕、`alreadyCertified`〔Catalog 已有 `/Perms /DocMDP`〕或 `tooManyFields`〔表單欄位太多，沒有全部看過〕），或不能簽署的原因：`encrypted`、`unsaved`（有還沒儲存的變更，包含崩潰復原留下的）、`certified`（認證簽章不允許任何變更）。簽署對話框一開啟就問，不能簽時不問使用者任何事。見 [signing.md](signing.md) | 否 | B3-06、B9-02、B9-03 |
| `choose_signing_file` | 無（不含路徑：主行程顯示開啟對話框，只列 `.pfx`、`.p12`） | `SigningFile`（`file`：號碼、`name`：檔名）或 `null`（使用者關閉了對話框）。檔案的位元組（最多 1 MiB，`MAX_CERTIFICATE_FILE_BYTES`）留在主行程的記憶體，直到選了另一個或 app 結束；只有最後選的號碼有效。不能讀取、空的、太大時是 `certificateUnreadable` | 否 | B3-06 |
| `list_signing_certificates` | 無 | `StoreCertificate[]`：目前使用者的「個人」存放區裡有私鑰的憑證（包含卡片上的），可以簽署的在前，最多 `MAX_STORE_CERTIFICATES`（100）張；每張有 `certificate`（號碼）、`subject`、`issuer`、`expires`（`{ year, month, day }`，UTC）、`problem`（`null` 或 `expired`、`notYetValid`、`notForSigning`）、`lastUsed`（`boolean`，最多一張為 `true`，表示 DER 的 SHA-256 符合設定檔記住的指紋；指紋本身不送給頁面）。只讀存放區，不開金鑰、不碰卡片；號碼換掉上一次列出的。見 [signing.md](signing.md) | 否 | B3-06、B9-04 |
| `has_last_signing_certificate` | 無 | `boolean`：設定檔目前是否記住一張這台電腦的簽署憑證指紋；不回傳指紋或任何憑證資料 | 否 | B9-04 |
| `forget_signing_certificate` | 無 | 無；清除設定檔記住的這台電腦簽署憑證指紋，寫不進去時回 `unreadable` | 否 | B9-04 |
| `sign_document` | `{ args: SignArgs }`：`doc`、`key`（`{ kind: "file", file, password }`：`choose_signing_file` 的號碼與密碼；或 `{ kind: "store", certificate }`：`list_signing_certificates` 的號碼，不帶密碼或 PIN）、`place`（`null`、`{ kind: "corner", pageIndex, corner, signatureImage? }`：`topLeft`、`topRight`、`bottomLeft`、`bottomRight` 與選用的已存簽名圖片 `SignatureImageId`，或 `{ kind: "field", field, signatureImage? }`：`check_signing` 列出的空白簽章欄位的號碼；不可見時為 `null` 且不允許 `signatureImage`）、`reason`（`null` 或最多 `LIMITS.maxSigningReasonBytes` 的一行文字）、`utcOffsetMinutes`（這台電腦的時區）、`certify`（`null` 或 DocMDP 認證等級 `noChanges`〔`/P 1`〕／`fillForms`〔`/P 2`〕／`fillFormsAndAnnotate`〔`/P 3`〕）；其他欄位一律拒絕。**沒有路徑**：主行程先檢查已選簽名圖片（若有）與憑證，再顯示另存對話框，不能選原檔 | `SignResult`（`name`：副本的檔名）或 `null`（使用者關閉了對話框）；副本同時在新分頁開啟。只有使用這台電腦的憑證並簽署成功（新 worker 驗證有效且目的檔已取代）時，主行程將憑證 DER 的 SHA-256 存進 `settings.json`；憑證檔、取消或失敗不寫也不改。密碼與解密的簽名圖片在主行程用後即清除。圖片已不存在或無法讀取時回 `signatureImageUnavailable`；憑證檔的問題在另存對話框之前就拒絕：`certificateUnreadable`（密碼不對或不是憑證，不分辨是哪一個）、`certificateExpired`、`certificateNotYetValid`、`certificateNotForSigning`、`certificateUnavailable`（這台電腦的憑證已不在、私鑰拿不到）；使用者關閉了詢問 PIN 的視窗是 `cancelled`；簽章放不進預留的空間是 `signatureTooLarge`，副本沒通過新 worker 的驗證（含認證簽章的 DocMDP 等級不符）是 `signatureNotValid`，都沒有留下檔案。見 [signing.md](signing.md) | 否 | B3-06、B9-03、B9-04 |
| `privacy_export` | `{ doc: DocumentId }`（不含路徑：主行程顯示另存對話框，不能選原檔） | `boolean`：`false` 表示使用者關閉了對話框。寫出清除中繼資料的副本，文件與原檔不變；加密的文件拒絕（見 [privacy-export.md](privacy-export.md)） | 否 | B2-03 |
| `get_ocr_languages` | 無 | `OcrLanguages`：`languages`（`code`、`bundled`、`bytes`；內附的在前，匯入的在後）與 `automatic`（`ocrLanguage: null` 代表的語言，沒有任何語言時為 `null`） | 否 | B2-10 |
| `import_ocr_language` | 無（不含路徑：主行程顯示開啟對話框，只能選一個 `.traineddata`） | `LanguageImport`：`imported`（帶最新的 `languages`）、`cancelled`，或 `refused`（`reason`：`unreadable`、`tooLarge`、`notLanguageData`、`badName`、`nameTaken`、`tooMany`）；檢查名稱、大小（`LIMITS.maxLanguageDataBytes`）與格式後複製到 app 的資料資料夾，什麼都不下載 | 否 | B2-10 |
| `remove_ocr_language` | `{ args: RemoveLanguageArgs }`：`code` | `OcrLanguages`；只能移除匯入的語言，內附的不能 | 否 | B2-10 |
| `start_ocr` | `{ args: OcrArgs }`：`doc` | 無；現在就辨識這份文件的掃描頁，不管設定是否自動；進度走開檔頻道（`ocr` 事件） | 否 | B2-10 |
| `stop_ocr` | `{ args: OcrArgs }`：`doc` | 無；停止辨識，已辨識的文字保留 | 否 | B2-10 |
| `set_ocr_focus` | `{ args: OcrFocusArgs }`：`doc`、`pageIndex` | 無；使用者正在看的頁面，優先辨識（頁碼超出範圍時回 `invalidArgument`） | 否 | B2-10 |
| `check_for_updates` | 無 | `UpdateCheck`：`upToDate`、`available`（`latest`）或 `noRelease`，都帶 `current`；主行程向固定的 GitHub 位址送出 app 唯一的網路請求，得不到可用的回答時回 `networkFailed`；查詢中再呼叫回 `invalidArgument`（見 [update-check.md](update-check.md)） | 否 | #64 |
| `describe_releases_page` | 無 | `LinkPreview`：固定的 GitHub Releases 頁面 | 否 | #64 |
| `search_text_index` | `{ args: IndexSearchArgs, onEvent: Channel<IndexSearchEvent> }`：`request`、`query`（同 `search` 的搜尋字串）、`caseSensitive`；其他欄位一律拒絕 | 無；有命中的文件依最近開啟的順序走頻道（`found`：`entry`（`IndexEntryId`，只在這次搜尋有效）、`displayName`、`totalHits`、`pagesWithHits`、`pages`（前 `LIMITS.maxIndexPagesPerDocument` 頁，各有 `pageIndex`、`hits` 與第一個命中前後的 `snippet`）、`partial`），**沒有路徑**；最後一個 `done`（`documents`、`found`）。檔案不在或改過的文件不送出，從索引刪除。索引關閉時只送 `done`。以 `cancel(args.request)` 停止，回 `cancelled`（見 [text-index.md](text-index.md)） | 否 | B3-21 |
| `open_indexed_document` | `{ args: OpenIndexedArgs }`（`{ entry }`，其他欄位一律拒絕） | `TabId`：以新分頁開啟上一次搜尋的那個結果的文件，結果走開檔頻道；前端開好後跳到命中的頁。檔案不在或改過時從索引刪除並回 `unreadable`；不是上一次搜尋的結果或索引關閉時回 `invalidArgument` | 否 | B3-21 |
| `get_text_index_status` | 無 | `TextIndexStatus`：`documents`（收錄的文件數）、`bytes`（加密後占用的大小） | 否 | B3-21 |
| `clear_text_index` | 無 | 無；刪除整個本機全文索引，先刪金鑰。索引開著時，之後開啟的文件再收錄 | 否 | B3-21 |
| `open_releases_page` | 無 | 無；把固定的 GitHub Releases 頁面交給系統瀏覽器（前端先顯示連結確認） | 否 | #64 |

### 開檔頻道（主行程 → 前端）

所有開檔結果（對話框、拖放、命令列參數、第二次啟動）都經由前端呼叫 `subscribe_open_events` 時傳入的 Tauri `Channel` 送出，內容是 `OpenEvent`。每個檔案一個分頁（MVP-14，ADR 0012），`TabId` 由主行程配發、不重複使用：

| `kind` | 欄位 | 意義 |
|---|---|---|
| `dragHover` | `active` | 檔案拖曳進入（`true`）或離開（`false`）視窗，畫布顯示拖放目標 |
| `opening` | `tab`、`displayName` | 新增分頁並開始開檔（或重試失敗的分頁）；前端 300 ms 後顯示載入中 |
| `opened` | `tab`、`info: DocumentInfo` | 開檔成功 |
| `passwordNeeded` | `tab`、`displayName`、`wrong` | 檔案加密，分頁詢問密碼；`wrong` 表示剛才的密碼不對（MVP-16） |
| `failed` | `tab`、`displayName`、`error: IpcError` | 開檔失敗，分頁顯示錯誤 |
| `tabLimit` | `ignoredFiles` | 已有 `LIMITS.maxTabs`（20）個分頁，這幾個檔案沒有開啟 |
| `closeRequested` | `tabs` | 使用者要關閉視窗（B2-02）：視窗先不關。`tabs` 是主行程知道有未儲存變更的分頁，前端詢問後呼叫 `close_window`；`tabs` 是空的時（只有頁面知道有變更，例如正在輸入的表單欄位，#153），前端先送出輸入的值再呼叫 `close_window(false)`，主行程發現有變更時會再送一次帶著分頁的事件 |
| `ocr` | `tab`、`progress: OcrProgress` | 辨識這個分頁掃描頁文字的進度：`doc`（分頁現在的文件）、`run`（`idle`、`running`、`done`、`stopped`、`noLanguage`、`failed`）、`pages`、`checked`（已看過的頁數）、`scans`（其中的掃描頁）、`recognised`、`failed`（B2-10，見 [ocr.md](ocr.md)）；有變化時送出，訂閱時也送出目前的進度 |
| `ocrPage` | `tab`、`doc`、`pageIndex` | 這一頁的文字辨識好了（或放棄了）：頁面關於文字的說法（選取、搜尋）變了，前端重新取得（B2-10） |

- **為什麼用 Channel 而不是 Tauri 事件**：前端要監聽事件就必須有 `core:event` 權限，而 Tauri 內建的拖放事件（`tauri://drag-drop`）會帶**完整路徑**，拿到權限的頁面也能收到。不授予任何 `core:event` 權限，路徑就不可能進入 WebView。
- 主行程只保留最新的頻道（頁面重新載入時取代舊的）。訂閱時送出**所有分頁目前的狀態**（`Documents::snapshot`，每個分頁一個 `opening`、`opened` 或 `failed`），讓重新載入的頁面恢復全部分頁；快照在事件佇列的鎖內取得，所以不會漏掉任何事件。訂閱前排隊的 `tabLimit` 提示也會送出。
- **每份文件有自己的 worker**（ADR 0012）：一份惡意 PDF 就算攻陷它的 worker，也碰不到其他分頁的文件。各分頁的開檔、渲染與搜尋互不等待；關閉分頁就結束它的 worker。
- **`DocumentId` 由主行程配發**，在所有分頁中不重複；它與 worker 內部的文件代號無關，worker 重新啟動後前端看到的 `DocumentId` 不變。每次編輯後文件換新的 id（B2-02）：id 代表內容，舊 id 的頁面、文字、連結不再提供。
- **單一執行個體**：app 已開啟時再次啟動（例如從檔案總管開啟 PDF），新的執行個體把命令列上的檔案交給第一個，然後結束；路徑只在兩個主行程之間傳遞。
- 驗證：MVP-06 以開發者工具在頁面重新載入時記錄所有 IPC 請求／回應、主行程注入的腳本（頻道訊息）、DOM、console 與 JS heap snapshot。從路徑含有特殊標記的資料夾開檔後，這些地方都找不到該標記，但都找得到檔名。

### 權限

`src-tauri/build.rs` 以 app manifest 宣告上述命令，因此每個命令都要在 `src-tauri/capabilities/main.json` 明確允許（`allow-subscribe-open-events` 等）。沒有授予任何 `core:*`、dialog、fs 權限；檔案對話框（開啟、匯出）由主行程顯示，前端無法指定路徑，也拿不到路徑（見下方「檔案對話框」）。

規則：

- `RenderPageArgs`、`SearchArgs` 使用 `deny_unknown_fields`：多出的欄位視為錯誤，不會被忽略。
- `RequestId` 由前端產生，只用來取消；主行程另外配發送給 worker 的 `RequestId`，前端無法直接指定 worker 端的請求。
- 主行程收到命令後先以 `validate` 模組檢查參數（縮放範圍、查詢長度、頁碼是否在範圍內），不合格回傳 `invalidArgument`。
- `DocumentInfo.displayName` 只能是檔名；`validate` 會拒絕含有 `/`、`\`、`:` 的值。
- `DocumentInfo.permissions`（MVP-19）：文件作者是否允許複製文字、列印、高品質列印、修改（`modify`）、組合文件（`assemble`，插入、刪除、旋轉頁面）、註解（`annotate`，B2-07）與填寫表單（`fillForms`，B2-09），由 worker 從加密字典讀取；未加密的文件全部為 `true`。見 [encryption.md](encryption.md)「權限」。
- `DocumentInfo.unsaved`（B2-02）：文件在開啟或上次存檔後有變更，檔案還沒有這些變更。
- `DocumentInfo.canUndo`／`canRedo`（B2-05）：有可以復原或重做的編輯。以密碼開啟的文件復原時要再輸入密碼。
- `DocumentInfo.recovery`（B2-13）：上一次執行留下、還沒回答的編輯：`none`、`available`（可以還原）或 `stale`（檔案已改變，不能還原）。見 [crash-recovery.md](crash-recovery.md)。
- `DocumentInfo.hasForm`（B2-09）：文件有表單，且沒有被扁平化。見 [forms.md](forms.md)。
- `DocumentInfo.encrypted`（B2-03）：文件有加密（有開啟密碼，或只有權限密碼）；沒有隱私匯出。
- `DocumentInfo.pageLabels`（B5-07）：文件的自訂頁碼標籤（`/PageLabels`，如 i、ii、1）。開檔時由 worker 安全走訪 number tree 取得，若無自訂標籤或與 1-based 實體頁碼完全相同則為 `None`。每個標籤長度最多 `LIMITS.maxPageLabelBytes`（64 bytes），已清除控制字元與不可見字元（見 [page-labels.md](page-labels.md)）。

### 檔案對話框（MVP-06、#86、B2-04）

`src-tauri/src/file_dialog.rs` 直接使用 Windows 的 `IFileOpenDialog`（開啟 PDF；原本由 `rfd` 顯示同一個對話框）、`IFileSaveDialog`（匯出純文字）與選擇資料夾模式的 `IFileOpenDialog`（匯出頁面圖片）：

- **不加入「最近使用的項目」**：加上 `FOS_DONTADDTORECENT`。沒有這個選項時，Windows 會把選到的檔案加進檔案總管的「最近」與工作列的跳躍清單，在 app 之外留下開過哪些檔案的紀錄；`rfd` 無法設定這個選項（#86）。
- 其餘沿用系統的預設選項（不改變行程的工作資料夾、只能選已存在的檔案），另外加上可以多選、只接受檔案系統中的檔案。
- 對話框在自己的執行緒上執行（單執行緒 COM），擁有者是 app 的視窗，在使用者完成前 app 的視窗不能操作，與 `rfd` 相同。
- 不在控制範圍內：
  - 在檔案總管中按兩下開啟 PDF 時，是檔案總管自己記錄；
  - 對話框本身會記得上次開啟的資料夾（Windows 以 app 的執行檔名稱保存），方便下次開啟。
- `rfd` 仍用來顯示缺少 WebView2 時的訊息框。
- 測試：
  - Rust 單元測試建立真正的對話框物件，讀回它的選項確認 `FOS_DONTADDTORECENT` 已設定，系統的預設選項也還在；
  - E2E 以 `file-dialog.ps1` 透過 UI Automation 找到對話框並回答：
    - `open.spec.ts`：先取消（沒有分頁），再輸入語料的路徑並按「開啟」（開啟分頁並渲染第一頁）；
    - `export.spec.ts`：另存純文字、選擇圖片的資料夾、取消。
  - 另存對話框出現後才填入建議的檔名：腳本等檔名框不再變動才輸入路徑，讀回確認後才按確定；確認不到就按取消並失敗，檔案不會存到別的地方。
  - 路徑要像使用者輸入的一樣：只設定檔名框的文字時，另存對話框（CI 上）仍以它建議的檔名存到它目前的資料夾。所以腳本放入「路徑＋一個字元」，再送一次真正的退格鍵。

### 目錄與 PDF 提供的文字（MVP-09）

`get_outline` 回傳 `OutlineResult`：依閱讀順序（父項在子項之前）排列的扁平清單，每項有 `depth`（0 為最上層）與 `target`，前端自行組成樹。

- **worker 自己走訪目錄物件**，不使用 MuPDF 的目錄載入器，原因有兩個：
  - MuPDF 的載入器每一層巢狀都遞迴一次，深層巢狀的惡意檔案可以耗盡堆疊。實測 20,000 層會讓 worker 崩潰。
  - 只要有一個目的地錯誤（例如指向不存在的頁面），MuPDF 就拒絕整份目錄。
- **走訪方式**：
  - 使用明確的堆疊，不遞迴。
  - 同一個物件第二次出現（循環）時截斷該分支。
  - 項目數與深度的上限分別是 `MAX_OUTLINE_ITEMS`、`MAX_OUTLINE_DEPTH`，超過時 `truncated = true`。
  - 單一項目的錯誤只讓該項目沒有 `target`。
- **目標**：
  - `/Dest` 與 `/GoTo` 解析成頁碼；主行程再檢查頁碼小於頁數，超出範圍視為協定違規。
  - `/URI` 由 `ipc_contract::text::classify_uri` 分類：
    - 只有 `http`、`https`、`mailto`（最長 `MAX_URI_BYTES`）是 `uri`，其餘一律是 `blocked`：
      - `javascript:` → `javaScript`；
      - 網路路徑（`\伺服器`、`smb:`、有主機的 `file://`）→ `networkShare`；
      - 其他 `file:` → `localFile`；
      - 其他 scheme → `other`。
    - `uri` **保留 PDF 原本的字元**，包括雙向控制與其他隱藏字元：確認對話框要把它們以 `[U+XXXX]` 標示並警示（MVP-12），不能悄悄移除。前端顯示任何 URI 時都先經過 `revealHidden`（`src/features/links/text.ts`）。
    - URI 字串的位元組：有 BOM 時是 UTF-16，合法的 UTF-8 就當 UTF-8，其他逐位元組對應。這樣以 UTF-8 寫入的 IDN 不會變成亂碼，偽裝的網域才看得出來。
  - `/Launch`、`/GoToR`、`/GoToE`、`/JavaScript`、`/SubmitForm`、`/ImportData` 都是 `blocked`，並記下動作種類。`target` 最多只帶檔名，不帶腳本內容。
  - 前端點擊 `uri` 項目時，以它在目錄中的位置確認並開啟（`describe_outline_link`／`open_outline_link`，#49）；點擊 `blocked` 項目時說明封鎖原因。
- **頁面連結**（`get_page_links`，MVP-12a）：見 [links.md](links.md)。
- **頁面文字**（`get_page_text`，MVP-15）：見 [text-selection.md](text-selection.md)。要複製的文字以 `copy_text_char` 處理：控制字元與空白改成空白，移除雙向文字控制與零寬字元，但不合併空白（每個字元都要保持在頁面上的位置）；主行程以 `is_clean_copy_text` 拒絕不符合的行。
- **PDF 提供的文字**（目錄標題、`blocked` 的 `target`）在 worker 內以 `clean_display_text` 處理：
  - 控制字元與換行改成空白；
  - 移除雙向文字控制（U+202A–U+202E、U+2066–U+2069 等）、零寬字元與 BOM，避免「exe.pdf」這類偽裝；
  - 合併連續空白，並截斷到 `MAX_TEXT_BYTES`。

  主行程的 `Validate` 會拒絕任何仍含這些字元的文字（`is_clean_display_text`）。前端一律以純文字顯示。
- **`LinkTarget` 的序列化**：JSON（給前端）用 `kind` 標籤；主行程與 worker 之間的 postcard 無法解碼 internally tagged enum，所以在非 human-readable 的格式改用 externally tagged。兩種格式都有 round-trip 測試（`ipc_contract::worker::tests`）。

### 頁面影像

`render_page` 的回傳值不是 JSON，而是 Tauri 的 raw binary response，前端拿到 `ArrayBuffer`，以 `src/ipc/raster.ts` 的 `decodeRaster` 解析：

| 位移 | 長度 | 欄位 |
|---|---|---|
| 0 | 4 | magic `PDFR` |
| 4 | 2 | 格式（u16 LE）：1 = RGBA8，不透明 |
| 6 | 2 | 保留（u16 LE），必須為 0 |
| 8 | 4 | 寬（u32 LE，像素） |
| 12 | 4 | 高（u32 LE，像素） |
| 16 | 寬 × 高 × 4 | 像素，由上到下逐列，無 padding |

主行程會把縮放比例降到點陣圖上限以內（`fit_scale`），所以回傳的寬高可能小於「頁面尺寸 × 縮放」；前端一律以回傳的寬高解碼，再縮放到頁面的顯示尺寸。排程、取消與快取見 [rendering.md](rendering.md)。

`RenderPageArgs` 帶 `region`（`RasterRegion`：`x`、`y`、`width`、`height`，B3-09）時，只畫頁面在這個縮放與旋轉下的點陣圖中的那一塊，縮放比例照要求、不降低，回傳的寬高就是區塊的寬高。區塊本身要符合點陣圖上限、落在頁面內，整頁在這個比例下的邊長不超過 `MAX_REGION_PAGE_SIDE_PX`（2^20 px）；否則是 `invalidArgument`。兩個行程以同一個 `raster::check_region` 檢查。搭配 `withoutAnnotations: true`（#719）時只繪製頁面內容與表單欄位，略過註解（供編輯既有文字方塊時遮蓋舊字）；未帶 `region` 而設 `withoutAnnotations: true` 會回傳 `invalidArgument`。

選擇理由：

| 方案 | 優點 | 缺點 | 結論 |
|---|---|---|---|
| **raw binary 命令回應** | 不經 JSON／base64；在 capability 系統內；可用 `RequestId` 取消 | 前端要自己畫到 canvas | ✅ 採用 |
| 自訂 URI scheme（`<img src="pdfpage://…">`） | 瀏覽器自帶快取與解碼 | 繞過 capability、頁面內任何內容都能請求、無法取消、需放寬 CSP `img-src`、每張都要編碼 PNG | ✗ |
| JSON 內 base64 | 最簡單 | 體積 +33%、編解碼成本高 | ✗ |

像素選 RGBA8 而非 PNG：canvas 的 `ImageData` 直接吃 RGBA，省去編碼與解碼。代價是傳輸量大（A4 在 150% 為 893 × 1263 px，約 4.5 MB）。B3-09 量到傳輸確實是大頁面的主要成本（每 MB 約 9 ms，比 worker 渲染還久），所以放得很大時只傳看得到的那一塊（`region`），見 [rendering.md](rendering.md) 的〈效能目標〉。

## 主行程 ↔ `pdf_worker`

### Framing

- 每個 frame：4 bytes 小端序 `u32` 長度，後接 payload。
- payload 是以 [postcard](https://docs.rs/postcard) 編碼的 `WorkerRequest`（主 → worker，stdin）或 `WorkerResponse`（worker → 主，stdout）。
- **長度在配置記憶體之前就檢查**，超過 `MAX_FRAME_BYTES`（80 MiB）立即失敗；worker 無法用假的長度讓主行程配置大量記憶體。
- 解碼後若還有剩餘位元組，視為錯誤（`TrailingBytes`）。
- 任何 frame 錯誤都視為 worker 失控：主行程終止 worker 並回報 `protocolViolation`（MVP-04）。

### 版本握手

1. worker 啟動後的第一個 frame 必須是 `WorkerResponse::Hello { protocol_version, worker_version }`。
2. 主行程以 `check_hello` 檢查；版本不同或第一個訊息不是 `Hello`，就終止 worker，不送出任何請求。
3. `Hello` 必須永遠是 `WorkerResponse` 的第 0 個 variant（有測試保護），因此不同版本的 worker 送來的 `Hello` 仍可解碼，錯誤訊息會是「版本不符」而非「解碼失敗」。
4. 目前版本 `PROTOCOL_VERSION = 0`。v0 期間任何變更都可能不相容，主行程與 worker 一起發布。

### 訊息

| `WorkerRequest` | 欄位 | 預期回應 |
|---|---|---|
| `Open` | `request`, `doc`, `file: FileHandle`, `password: Option<Password>` | `Opened` 或 `Error`；加密文件沒有密碼時是 `Encrypted`（`WorkerError.password_key` 帶著查找記住的密碼用的鍵，ADR 0017，B2-23），密碼不對時是 `WrongPassword`（MVP-16） |
| `Render` | `request`, `doc`, `page_index`, `scale`, `rotation` | `Rendered` 或 `Error` |
| `RenderRegion` | `request`, `doc`, `page_index`, `scale`, `rotation`, `region: RasterRegion` | `Rendered`（大小等於 `region`，主行程檢查）或 `Error`；只畫頁面點陣圖中的那一塊，整頁可以超過點陣圖上限（B3-09，見 [rendering.md](rendering.md)） |
| `GetOutline` | `request`, `doc` | `Outline` 或 `Error` |
| `GetPageLinks` | `request`, `doc`, `page_index` | `PageLinks` 或 `Error` |
| `GetPageText` | `request`, `doc`, `page_index` | `PageText`（`lines`、`truncated`、`recognised`）或 `Error`；沒有文字的掃描頁在辨識之後回傳辨識出的文字，`recognised` 為 true（B2-10） |
| `SummariseRedactions` | `request`, `doc` | `RedactionSummary` 或 `Error`（B2-19，見 [redaction.md](redaction.md)） |
| `VerifySignatures` | `request`, `doc` | `Signatures`（`report: SignatureReport`，最多 `MAX_SIGNATURES` 筆；沒有簽署者的簽章不會有名字，主行程檢查）或 `Error`；驗證的是 worker 保存的檔案位元組，不是編輯後的文件（B2-14） |
| `RenderPng` | `request`, `doc`, `page_index`, `scale` | `Png`（PNG 位元組，最多 `MAX_PNG_BYTES`，主行程檢查簽名）或 `Error`；不旋轉，匯出用（B2-04） |
| `SearchPage` | `request`, `doc`, `page_index`, `query`, `case_sensitive`, `max_hits` | `PageSearched`（`hits`、`has_text`）或 `Error`；整份文件的搜尋由主行程逐頁驅動，見 [search.md](search.md) |
| `Edit` | `request`, `doc`, `edit`（`WorkerEdit`：`RotatePages { pages, degrees }`、`DeletePages { pages }`、`MovePages { pages, before }`、`InsertBlankPage { at, like }`、`InsertPages { at, source, text_boxes }`：`source` 是 `PrepareSource` 做出來的檔案，`text_boxes` 是主行程為來源文字方塊準備的排版模型，B2-06、B3-23，見 [merge.md](merge.md)） | `Edited`（套用後的 `pages` 與 `page_labels`）或 `Error`；只改記憶體中的文件（B2-02）。文件在開啟後寫出過，或有編輯加了物件之後才失敗時，先回一次 `ReopenFirst`，什麼都沒有改；要先 `Reopen`，再送一次同樣的編輯。沒有 `Reopen` 就再送，也會照做，見 [saving.md](saving.md) |
| `Revert` | `request`, `doc`, `edits`（`WorkerEdit` 的清單，最多 `MAX_UNDO_EDITS` 個）, `password`（以密碼開啟的文件才有，用完即清除） | `Edited`（套用後的 `pages` 與 `page_labels`）或 `Error`；從保留的位元組重新開啟並依序套用，全部成功才取代文件（復原，B2-05） |
| `Reopen` | 同 `Revert`；`edits` 就是文件現在有的編輯 | `Edited` 或 `Error`；同 `Revert`，並帶著已辨識的文字、圖層的顯示與格式腳本做出來的顯示文字；執行表單腳本的副本留著（`Revert` 會丟掉它）。頁面、註解、欄位或書籤的編號和原來不同時是 `Internal`，文件不變。`Edit` 或 `Save` 回 `ReopenFirst` 之後用，見 [saving.md](saving.md) |
| `Rebase` | `request`, `doc`, `file`（唯讀 handle：剛存好的檔案） | `Rebased`；之後復原從這個檔案的位元組重新開啟。不解析檔案，不需要密碼 |
| `WriteIdentifier` | `request`, `doc`, `file`（只能寫入的新暫存檔）, `identifier: Option<[u8; 16]>`, `password`（加密檔案的權限密碼，用完即清除） | `Saved`（一定是 `incremental`）或 `Error`：把文件開啟（或上次存檔）時的檔案位元組另外開啟一次，在文件資訊字典放入（或取出）文件識別碼，以增量更新寫出：原本的位元組在前、不變。開著的文件不變。已簽章是 `Signed`；加密而不是權限密碼是 `NotAllowed`；MuPDF 修復過的檔案是 `Corrupted`（B3-05，ADR 0010） |
| `Save` | `request`, `doc`, `file`（**只能寫入**的 handle，指向主行程建立的新暫存檔） | `Saved`（`bytes`、`incremental`）或 `Error`（`DiskFull`、`Unwritable`、`LimitExceeded` 等；`ReopenFirst`：已簽章的文件在開啟後寫出過，要先 `Reopen`，什麼都沒有寫；寫出後沒有編輯時不需要，寫出的就是目前的檔案）；逾時 5 分鐘，見 [saving.md](saving.md) |
| `EncryptedCopy` | `request`, `doc`, `file`（同 `Save`）, `open_password`（可以沒有）, `owner_password`, `restrictions` | `Saved`（`incremental` 一律為 false）或 `Error`（已加密或有簽章的文件、不能有的密碼：`InvalidRequest`）；兩個密碼的處理同 `Open`（送出後清除、worker 收到後清除）；開著的文件不變（B2-15） |
| `DecryptedCopy` | `request`, `doc`, `file`（同 `Save`）, `password` | `Saved`（`incremental` 一律為 false）或 `Error`（未加密或有簽章的文件：`InvalidRequest`；密碼錯誤：`Encrypted`；有限制但非權限密碼：`NotAllowed`）；密碼的處理同 `Open`（送出後清除、worker 收到後清除）；開著的文件不變（#586） |
| `CompressedCopy` | `request`, `doc`, `file`（同 `Save`）, `quality`, `max_side`（可以沒有） | `Compressed`（`bytes`、`before`、`images`、`changed`、`partial`）或 `Error`（加密或有簽章的文件、不是尺寸的上限：`InvalidRequest`；太多物件：`LimitExceeded`）；寫出圖片重新編碼的副本，worker 中的文件不變（B3-01，見 [compress-images.md](compress-images.md)） |
| `ExifCleanCopy` | `request`, `doc`, `file`（同 `Save`） | `ExifCleaned`（`bytes`、`pictures`、`cleaned`）或 `Error`（加密或有簽章的文件：`InvalidRequest`；有圖片的儲存方式無法安全清除：`PictureNotCleaned`）；寫出清除圖片 EXIF 的副本，圖片不重新編碼，worker 中的文件不變（B3-04，見 [batch.md](batch.md)） |
| `PrepareSignature` | `request`, `doc`, `file`（同 `Save`）, `signature`（`NewSignature`：`signer`、`reason`、`time`（`SigningTime`，帶時區）、`target`（`SignatureTarget`：`Invisible`、`Corner`（`VisibleSignature`：`page_index`、`corner`、`lines`、`picture`）或 `ExistingField`（`ExistingFieldSignature`：`field`、`lines`、`picture`）；`lines`：方框裡的字、`picture`：選用的簽名 PNG 位元組，送出與丟棄後抹除，worker 重驗證尺寸與區塊並重解碼像素以剝除中繼資料）、`certify`（`null` 或 `Certification`：`NoChanges`／`FillForms`／`FillFormsAndAnnotate`，寫入簽章字典的 `/Reference` DocMDP 與 Catalog 的 `/Perms /DocMDP`，保留既有 `/Perms` 其他項目）） | `SignaturePrepared`（`bytes`、`contents_start`、`contents_end`：`/Contents` 的 `<…>` 在檔案裡的位置，正好是 `SIGNATURE_RESERVE_BYTES` 個十六進位 0 加上兩個角括號）或 `Error`（加密的文件、認證簽章不允許任何變更、或要求認證但已有簽章或 `/Perms /DocMDP`：`NotAllowed`；圖片無法使用：`InvalidRequest`；MuPDF 修復過的檔案：`Corrupted`）；把文件開啟（或上次存檔）時的檔案位元組另外開啟，加上簽章欄位與預留的空間，以增量更新寫出：原本的位元組在前、不變，`/ByteRange` 涵蓋空間以外的每一個位元組。開著的文件不變。簽章由主行程填入，副本由另一個新的 worker 驗證（B3-06、B9-03，見 [signing.md](signing.md)） |
| `PrivacyCopy` | `request`, `doc`, `file`（同 `Save`）, `id`（16 bytes，主行程產生的亂數） | `Saved`（`incremental` 一律為 false）或 `Error`（加密的文件：`InvalidRequest`；太多物件：`LimitExceeded`）；寫出清除中繼資料的副本，worker 中的文件不變（B2-03，見 [privacy-export.md](privacy-export.md)） |
| `PrepareSource` | `request`, `file`（**唯讀** handle：使用者選的 PDF）, `password`（加密的檔案才有，用完即清除） | `Source`（`bytes`：乾淨、沒有加密的 PDF，最多 `MAX_SOURCE_BYTES`；`pages`；`security`：這個檔案的主動內容掃描；`text_boxes`：來源檔文字方塊清單，最多 `MAX_SOURCE_ANNOTATIONS` 個）或 `Error`（要密碼：`Encrypted`；密碼不對：`WrongPassword`；作者不允許取出頁面：`NotAllowed`；太大：`LimitExceeded`）；worker 不保留任何東西（B2-06、B3-23，見 [merge.md](merge.md)） |
| `PrepareTextBox` | `request`, `font: FontData`, `text` | `TextBoxPrepared` 或 `Error`；將單一段文字排版並切出字型子集（B2-28） |
| `PrepareTextBoxes` | `request`, `font: FontData`, `texts`（最多 `MAX_PREPARE_TEXT_BOXES` 個，文字總大小不超過 `MAX_PREPARE_TEXT_BOXES_TEXT_BYTES`） | `TextBoxesPrepared`（`models: Vec<PreparedTextBoxModel>`，段數與 `texts` 相同，包含 `Prepared` / `Refused` / `Deferred`；worker 累計子集大小，下一段放進來會超過 `MAX_PREPARE_TEXT_BOXES_RESPONSE_BYTES` 時標記為 `Deferred` 留給主行程下一批重送，保證回應子集總大小不超過上限；合約規則：出現 `Deferred` 時前面至少要有一個 `Prepared`，且第一個 `Deferred` 之後全部都必須是 `Deferred`，不符合時主行程視為 `ProtocolViolation` 呼叫 `lost_on` 標記文件損壞並停止準備文字方塊）；同一字型批次排版，只解析一次字型（B3-23，Issue #381、#391） |
| `PrepareStampImage` | `request`, `file`（唯讀 handle：使用者選的圖片，PNG 或 JPEG） | `StampImage`（`png`：只含像素的 PNG，最多 `MAX_STAMP_PNG_BYTES`；`width`、`height`，每邊最多 `MAX_STAMP_SIDE_PX`；主行程檢查簽名、標頭與它們一致）或 `Error`（不是可用的圖片：`InvalidRequest`；太大：`LimitExceeded`）；自訂圖片印章用，見 [annotations.md](annotations.md)（B2-08） |
| `ExportDocx` | `request`, `doc`, `pages`（不重複，檔案裡依給的順序）, `file`（**只能寫入**的 handle） | `Saved`（`incremental` 一律為 false）或 `Error`（沒有頁面或重複：`InvalidRequest`；頁碼不存在：`PageOutOfRange`；太大：`LimitExceeded`）；寫出這些頁面的文字與圖片組成的 Word 文件，worker 中的文件不變（B3-02，見 [docx-export.md](docx-export.md)） |
| `WatermarkCopy` | `request`, `doc`, `file`（同 `Save`）, `watermark`（`WorkerWatermark`：與前端的 `Watermark` 同樣的欄位，postcard 帶得了的形式）, `picture`（圖片浮水印的印章 PNG，最多 1 MB；字的浮水印沒有） | `Saved`（`incremental` 一律為 false）或 `Error`（加密的文件、不能成立的浮水印、不是印章 PNG：`InvalidRequest`）；開著的文件不變（B3-04，見 [watermark.md](watermark.md)） |
| `CreatePdf` | `request`, `sources`（1 到 `MAX_CREATE_SOURCES` 個 `CreateSource`：**唯讀**的 handle 與種類 `CreateKind`）, `file`（**只能寫入**的 handle，同 `Save`）；沒有開啟任何文件 | `Created`（`bytes`、`pages`）或 `Error`（來源檔打不開或不是它說的格式：`Corrupted`；太大、太多頁：`LimitExceeded`；種類不能一起：`InvalidRequest`）；逾時 5 分鐘。一次只有一個來源在記憶體中（B3-03，見 [create-pdf.md](create-pdf.md)） |
| `SavePages` | `request`, `doc`, `pages`（不重複，檔案裡依文件的順序）, `file`（**只能寫入**的 handle） | `Saved`（`incremental` 一律為 false）或 `Error`（加密的文件：`InvalidRequest`；頁碼不存在：`PageOutOfRange`）；寫出這些頁面組成的文件，worker 中的文件不變（B2-06，見 [split.md](split.md)） |
| `OcrLoad` | `request`, `language`（`eng`、`chi_tra`…）, `data`（`.traineddata` 的位元組，最多 `MAX_LANGUAGE_DATA_BYTES`） | `OcrLoaded` 或 `Error`（不是語言資料：`InvalidRequest`）；取代已載入的語言，丟掉排隊中的頁面（B2-10，見 [ocr.md](ocr.md)） |
| `OcrPage` | `request`, `doc`, `page_index`, `max_millis` | `OcrChecked`（`state`：`NotScan`、`Recognised`、`Queued`、`Failed`、`Full`、`NoLanguage`）或 `Error`；看這一頁是不是掃描頁，是就畫成灰階圖放進佇列，由 worker 自己的辨識執行緒在背景辨識，立刻回應。判斷不需要語言：不是掃描頁就回 `NotScan`；掃描頁而還沒載入語言時回 `NoLanguage`，主行程這時才送 `OcrLoad`（B2-10） |
| `OcrPoll` | `request` | `OcrPolled`（`finished`：最多 `MAX_OCR_RESULTS` 個 `{ doc, page_index, outcome }`，`waiting`）；取走上次之後辨識完的頁面。`outcome` 是 `Recognised { chars }`、`TimedOut` 或 `Failed` |
| `OcrStop` | `request` | `OcrStopped`；丟掉排隊中的頁面，停止正在辨識的那一頁 |
| `Cancel` | `target` | 無（被取消的請求回 `Error { code: Cancelled }`，或已完成則照常回應） |
| `Close` | `doc` | 無 |
| `Shutdown` | — | worker 結束 |

`FileHandle` 是主行程複製進 worker 行程的 handle 值（ADR 0008）：`Open`、`Rebase` 與 `PrepareStampImage` 是唯讀開啟的檔案，`Save`、`PrivacyCopy`、`CompressedCopy`、`ExifCleanCopy`、`ExportDocx`、`WriteIdentifier` 與 `PrepareSignature` 是只能寫入的新暫存檔（B2-02、B2-03、B3-01、B3-04、B3-02、B2-08、B3-05、B3-06）。**worker 永遠拿不到路徑**；交付方式記錄在 `docs/architecture/worker-sandbox.md`。

`WorkerResponse` 的每個值在使用前都要通過 `Validate`：頁數、頁面尺寸、座標是否為有限數且在範圍內、點陣圖大小與像素長度是否一致、字串與清單長度、目錄是否為合法的前序結構、連結 id 是否屬於回報的頁面等。

## 取消與逾時

- 取消是盡力而為：worker 收到 `Cancel` 後，若目標請求尚未完成就丟棄，並回 `Error { code: Cancelled }`。
- 主行程對每個 worker 請求設逾時；逾時即終止並重啟 worker，前端收到 `workerTimeout`（逾時長度由 MVP-04 決定）。

## 錯誤

前端依 `ErrorCode` 顯示在地化文字；`IpcError.message` 只給日誌使用，不得包含路徑或文件內容。

| `ErrorCode` | 意義 |
|---|---|
| `unknownDocument` | 文件代號不存在或已關閉 |
| `invalidArgument` | 參數不合法（含頁碼超出範圍） |
| `cancelled` | 請求已取消 |
| `notPdf` | 不是 PDF |
| `corrupted` | PDF 損毀，無法解析 |
| `encrypted` | 需要密碼（分頁會詢問，MVP-16） |
| `unsupportedEncryption` | 加密方式不支援（例如以憑證加密） |
| `notAllowed` | 文件的作者不允許（MVP-19）：目前只有「取出檔案的頁面」（B2-06） |
| `unreadable` | 無法讀取（權限不足等） |
| `tooLarge` | 檔案超過大小上限 |
| `limitExceeded` | 結果超過上限（例如渲染尺寸） |
| `workerCrashed` | worker 崩潰，已重啟 |
| `workerTimeout` | worker 逾時，已重啟 |
| `protocolViolation` | worker 送出不合法的訊息，已終止 |
| `readOnly` | 存檔：檔案或資料夾唯讀、拒絕寫入（B2-02） |
| `diskFull` | 存檔：磁碟已滿 |
| `fileInUse` | 存檔：其他程式開著檔案而不允許取代 |
| `changedOnDisk` | 存檔：檔案在開啟後被其他程式修改過，不覆寫 |
| `unwritable` | 存檔：其他寫入失敗 |
| `signed` | 文件有數位簽章，而要求的動作會寫進它的檔案（機敏標記，B3-05，ADR 0010） |
| `networkFailed` | 檢查更新：GitHub 沒有給出可用的回答（離線、被擋，或不是預期的回應）（#64） |
| `fontUnavailable` | 文字方塊（B2-28）：選的字型已不在這台電腦，或讀不到它的檔案 |
| `fontInvalid` | 文字方塊：字型檔不是 worker 讀得懂的字型 |
| `fontNotTrueType` | 文字方塊：字型不是 TrueType 輪廓（OpenType／CFF） |
| `fontVariable` | 文字方塊：可變字型 |
| `fontColour` | 文字方塊：彩色字型 |
| `fontNotEmbeddable` | 文字方塊：字型的授權不允許嵌入文件 |
| `fontMissingGlyphs` | 文字方塊：字型沒有文字中某個字元的字形 |
| `textNotSupported` | 文字方塊：文字需要字形變化（阿拉伯文、希伯來文、印度系文字、組合記號、方向控制字元） |
| `pictureNotCleaned` | 批次處理的清除 EXIF（B3-04）：有一張圖片的儲存方式無法在不改變它的情況下拿掉資訊，沒有做副本 |
| `damaged` | 檔案的損壞在開啟之後才被發現，修復會少掉頁面、表單欄位或已做的編輯（#958）：沒有編輯、沒有寫出，原檔不變，見 [saving.md](saving.md)「開啟之後才發現的損壞」 |
| `certificateUnreadable` | 簽署（B3-06）：憑證檔的密碼不對，或檔案不是憑證；刻意不分辨是哪一個 |
| `certificateExpired` | 簽署：憑證已經過期 |
| `certificateNotYetValid` | 簽署：憑證還沒生效 |
| `certificateNotForSigning` | 簽署：憑證檔裡沒有私鑰，或憑證的金鑰用途不含數位簽章 |
| `signatureTooLarge` | 簽署：簽章比文件預留的空間（`SIGNATURE_RESERVE_BYTES`）大，沒有做副本 |
| `signatureNotValid` | 簽署：簽好的副本沒有通過新 worker 的驗證，沒有存檔 |
| `certificateUnavailable` | 簽署：這台電腦的憑證已不在存放區，或它的私鑰拿不到（卡片拔出） |
| `signatureImageUnavailable` | 簽署：所選的已存簽名圖片已不在或無法讀取（#744） |
| `batesOverflow` | 批次處理頁碼與 Bates（B3-19）：檔案的 Bates 編號加上頁數超出位數上限，未建立副本 |
| `noPageToMark` | 批次處理頁碼與 Bates（B3-19）：檔案沒有要加標記的頁，或指定的頁面超出檔案頁數，未建立副本 |
| `internal` | 其他內部錯誤 |

worker 端的 `WorkerErrorCode` 以 `From` 轉換對應到上表。

## 上限

定義於 `crates/ipc_contract/src/limits.rs`，前端透過產生的 `LIMITS` 常數取得同一組數值。

| 上限 | 值 | 備註 |
|---|---|---|
| 單一 frame | 80 MiB | 足以容納一張最大點陣圖 |
| 頁數 | 100,000 | |
| 頁面邊長 | 1,000,000 pt | 只擋荒謬值；記憶體由點陣圖上限控制 |
| 多邊形／折線頂點數（MAX_SHAPE_VERTICES） | 1,000 個 | 單一多邊形或折線的頂點數量上限，多邊形至少 3 個、折線至少 2 個且相鄰兩點不可相同（B7-10） |
| 渲染縮放 | 0.01 – 64 | 1.0 = 72 dpi |
| 點陣圖邊長 | 8,192 px | |
| 點陣圖面積 | 4096 × 4096 px（64 MiB RGBA） | MVP-07 可依量測調整 |
| 目錄項目／深度 | 10,000／64 | 超過時 worker 截斷並設 `truncated` |
| 每頁連結 | 2,000 | |
| URI | 32,768 bytes | MVP-12 須能完整顯示 10,000 字元的 URL |
| 短文字（目錄標題、被封鎖動作的目標） | 1,024 bytes | |
| 搜尋字串 | 1,024 bytes | |
| 密碼 | 1,024 bytes | 不可為空、不可含 NUL；PDF 本身最多用到 127 bytes（MVP-16） |
| 搜尋結果 | 10,000 筆 | 超過時 `truncated` |
| 每筆結果的 quad | 64 | |
| 頁碼標籤長度（MAX_PAGE_LABEL_BYTES） | 64 bytes | 單一頁碼標籤 UTF-8 長度上限，去除控制字元與不可見字元（B5-07） |
| 頁碼文字片語長度（MAX_PAGE_NUMBER_PART_CHARS） | 32 字元 | 主行程依介面語言解析並透過 `WorkerPageNumberFormat` 交給 worker 的頁碼前後綴分段上限（ADR 0029、#684） |
| 頁碼標籤樹節點數（MAX_PAGE_LABEL_NODES） | 256 | `/PageLabels` number tree 走訪節點上限，超過時停止並視為無標籤（B5-07） |
| 頁碼標籤樹深度（MAX_PAGE_LABEL_DEPTH） | 16 | `/PageLabels` number tree 走訪深度上限（B5-07） |
| 頁碼標籤項目總數（MAX_PAGE_LABEL_ITEMS） | 200,000 | `/PageLabels` 走訪期間 `/Kids` 與 `/Nums` 項目總數上限，超過時停止並視為無標籤（B5-07） |
| 一筆遮蔽群組的範圍數（MAX_REDACTION_GROUP_RECTS） | 16 | 一個號碼跨越的行數上限（Issue #330） |
| 每頁文字（選取與複製） | 100,000 字元 | 超過時 worker 截斷並設 `truncated`（MVP-15） |
| 批次準備文字方塊數量（MAX_PREPARE_TEXT_BOXES） | 200 段 | 單一請求準備多個文字方塊的段數上限（Issue #381） |
| 批次準備文字總大小（MAX_PREPARE_TEXT_BOXES_TEXT_BYTES） | 800 KiB | 單一請求所有文字長度總和上限（Issue #381） |
| 批次準備回應總大小（MAX_PREPARE_TEXT_BOXES_RESPONSE_BYTES） | 32 MiB | 單一請求所有子集位元組總和上限，遠低於 frame 限制（Issue #381） |
| 錯誤訊息／顯示名稱 | 1,024 bytes | |
| 分頁 | 20 | 每個分頁一個 worker（MVP-14，ADR 0012） |
| 在這台電腦上標記的機敏文件清單 | 1,000 筆 | 再標記一份時，最舊的一筆離開清單，檔案的標記不變（B3-05） |
| 從機敏文件複製一次的文字 | 16 MiB（UTF-8） | 由主行程寫入剪貼簿，所以經過 IPC（B3-05） |
| 簽署用的憑證檔 | 1 MiB | `.pfx`／`.p12`，由主行程讀進記憶體（B3-06） |
| 簽署的原因 | 256 bytes（UTF-8） | 一行，不能有控制字元（B3-06） |
| 列出的這台電腦的憑證 | 100 張 | 可以簽署的在前，其餘不列（B3-06） |
| 簽章的預留空間 | 32 KiB | `/Contents` 的十六進位 0，放得下 CMS 簽章與一般的憑證鏈；放不下時 `signatureTooLarge`（B3-06） |
| 本機全文索引的文件 | 2,000 份、加密後共 256 MiB | 超過時刪掉最久沒開的（B3-21，ADR 0026） |
| 索引中一份文件的文字 | 16 MiB（UTF-8） | 超過時只收錄前面的頁面，結果帶 `partial` |
| 索引搜尋一份文件列出的頁 | 20 | 頁數另外以 `pagesWithHits` 告知；命中數最多 10,000 |
| 索引搜尋結果前後的文字 | 各 40 字元 | 純文字，沒有控制字元與看不見的格式字元 |

## 座標系統

頁面空間：PDF point，原點在**未旋轉**頁面的左上角，y 向下（與 MuPDF 相同）。`Rect`、`Quad`、連結目的地都使用頁面空間；前端依目前縮放與旋轉自行轉換成螢幕座標。

## 刻意不存在的訊息

以下能力在合約中**不存在**，新增任何一項都必須先提 ADR：

- 以路徑開啟或讀取檔案（前端與 worker 都拿不到路徑）
- 執行指令或啟動程式
- 開啟任意 URL：外部連結以 `LinkId` 開啟（`open_link`），主行程向 worker 重新取得該頁的連結、找出這個 id、再次檢查 scheme 並正規化，再交給系統；`LinkArgs` 沒有任何 URI 欄位，多出的欄位會被拒絕。前端送來的 URI 字串一律不採信
- 任何連網請求

## 修改合約的流程

1. 修改 `crates/ipc_contract` 的 Rust 型別或上限。
2. 執行 `pnpm ipc:generate` 重新產生 `src/ipc/generated/contract.ts`（`cargo test` 中的 `generated_typescript_is_up_to_date` 會在忘記產生時失敗）。
3. 更新本文件。
4. PR 加上 `needs-security-review`（AGENTS.md：修改 IPC 協定屬於安全變更）。
