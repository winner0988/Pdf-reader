# MuPDF 綁定與建置

對應工作卡 MVP-03、ADR 0003。記錄 MuPDF 如何進入專案、如何建置、關掉了什麼，以及還沒解決的事。

## 選擇

| 選項 | 優點 | 缺點 | 結論 |
|---|---|---|---|
| **`mupdf` crate（messense/mupdf-rs）** | 安全的 Rust API；以 Cargo feature 在編譯期關閉 JavaScript 等功能；維護中（2026-06 發布 0.8.0，約 170 萬次下載） | 版本跟隨 crate 發布；Windows 建置需要 LLVM | ✅ 採用 |
| 自行以 bindgen 包裝 MuPDF C API | 完全掌控 | 要自己維護 unsafe FFI 與建置腳本，工具鏈需求相同 | ✗ |
| 使用預先編譯的 MuPDF DLL | 建置快 | 來源無法驗證的二進位檔（AGENTS.md 禁止） | ✗ |

## 版本與來源

| 項目 | 值 |
|---|---|
| Rust crate | `mupdf = "=0.8.0"`、`mupdf-sys 0.8.0`（精確固定） |
| MuPDF | 1.28.7（原始碼隨 `mupdf-sys` fork 取得） |
| 取得方式 | `mupdf`、`mupdf-sys`：git（見下方「`mupdf-sys` 的來源」），`Cargo.lock` 記錄 commit。`mupdf-fonts-droid`：crates.io，`Cargo.lock` 記錄 SHA-256，cargo 下載時驗證 |
| 授權 | `mupdf`、`mupdf-sys` 與 MuPDF 皆為 AGPL-3.0（或向 Artifex 購買商業授權），見 DEC-02（#2） |

升級 MuPDF 一律視為安全變更（`needs-security-review`）。**cargo-deny 的弱點資料庫只涵蓋 Rust crate，不涵蓋 MuPDF 的 C 程式碼**，也不涵蓋 MuPDF 內附的第三方函式庫（OpenJPEG、FreeType 等）；發行前的例行對照程序見 [release.md](../release.md#發行前) 的檢查表。內嵌第三方 C 函式庫的完整清單、版本與更新方式見 [bundled-libraries.md](../security/bundled-libraries.md#清單查證與更新程序)（#553）。

### 升級與來源變更規則

凡涉及升級 MuPDF 版本，或變更 `mupdf-sys` 的來源（包括修改 `Cargo.toml` 中 `[patch.crates-io]` 的 `rev`、換 fork 或回到 crates.io）的 PR，必須滿足以下三項條件方可完成：

1. **更新清單與依據**：照新的原始碼更新 [bundled-libraries.md](../security/bundled-libraries.md#清單查證與更新程序) 的版本、commit、查證依據與查驗日期。
2. **重做已知問題對照**：對清單列出的每個第三方函式庫重新到 OSV、NVD 與各專案安全公告或版本說明查核已知問題，對照結果照 [SECURITY.md](../../SECURITY.md) 私下交給負責人（不寫進 PR、commit 或 CHANGELOG）。
3. **比對公開語料掃描差異**：執行公開語料庫完整掃描（`corpus-sweep`），比對與前一版本的每頁文字與渲染雜湊差異；若有預期中的差異（如反鋸齒微調或字型修正），需記錄於 `tests/corpus-sweep/approved-differences.tsv` 並在 PR 說明中列出涵蓋頁數與原因（詳見 [corpus-sweep.md](../security/corpus-sweep.md)）。

三件事都做完，該 PR 才算完成。

### `mupdf-sys` 的來源

- **為什麼用 fork**：crates.io 停在 0.8.0，內附的是 1.27.2。第一次建置時 cargo 要下載 MuPDF 與它所有第三方函式庫的 git 歷史（約 850 MB），之後存在 `~/.cargo/git`。
- **分支與 commit**：來源是 <https://github.com/winner0988/mupdf-rs> 的分支 `fix/pdf-reader-tiling-time-text-align`（合併了 `fix/pdf-reader-redaction-glyph-boxes` 的 `17332126`，兩者都接在 `fix/pdf-reader-structure-parent-leak` 的 `7bb93b29e1b0eda481842c51aa3df053358b8f52` 之後，後者接在 `fix/pdf-reader-device-names-appearance-loops` 的 `4ba654f52147af6d70c31d96a397574b60de3f69` 之後，後者接在 `pdf-reader-238-form-scripts` 的 `612fe5514e0627e209a3687dec0d3bacece39064` 之後；`pdf-reader-238-form-scripts` 由 `v0.8.0-mupdf-1.28` 的 `3add151ab69942749e794e46358a02f8d34a2f45` 分出），commit 為 `23cf2c6f7f1d227a60c6b4cecaa6f3abc69447bc`。它帶了：
  - 子模組指到 MuPDF 1.28.7（`7f219ad862f17bb33eb1f4f716a8c03c1b588d9e`，#799）；
  - `src/page.rs` 補上 `table_hunt_options`（`vertically_collapse_bordered_cells: 0`，行為與 1.27.2 相同）；
  - 根目錄 `Cargo.toml` 的字型 crate 拿掉 `path`，改從 crates.io 取；
  - `mupdf-sys/build.rs` 以 `FZ_ENABLE_MD=0` 關掉 1.28 新增的 Markdown 讀取器；
  - Tesseract 的修補：#563 的 5 個、#577 的 22 個，加 #580 的 10 個上游 commit（和 MuPDF 內附的原始碼比，33 個檔案 +549 −80）；原始碼裡既找不到未修正、也找不到修正後的寫法時，建置失敗；MuPDF 開始編譯 Tesseract 的舊引擎或 `FAST_FLOAT` 時也會失敗；
  - FreeType 的修補：#626 套的上游 FreeType 2.15.0 的 12 個 commit（和 MuPDF 內附的 2.14.3 比，6 個檔案 +67 −40）；原始碼裡既找不到未修正、也找不到修正後的寫法時，建置失敗；
  - 文字擷取的修補，是我們自己寫的（上游的 1.28.x 與 master 到 2026-11-23 都還沒修）；和 Tesseract 的修補一樣，找不到未修正、也找不到修正後的寫法時，建置失敗：
    - `source/pdf/pdf-op-run.c`（#628、#638、#678）：1.28 把文字繪製模式 4～7 的字另外累積一份，在 ET 時當成裁切套用，也當成裁切的文字送給裝置。修補之後，這一份一律不帶字元（`-1`，和一個字元對應多個字形時多出來的字形一樣，文字裝置會略過）；模式 7 的字在它那一段送出時，和模式 3 一樣當成看不見的文字送給裝置，所以每個字元都擷取一次，順序和內容相同；ET 不看最後一段的模式，一律套用累積的裁切。修好的問題：
      - 模式 4～6 的字畫出來之後，結構化文字裝置把裁切的那一份又擷取一次（#628）；
      - ET 時看文字物件最後一段的模式決定要不要裁切，文字物件換回模式 0～3 時，裁切與模式 7 的字都不見了（#638）；
      - 一個字形對到好幾個字元時，裁切的那一份只有第一個字元，模式 7 的字少了其他字元，例如 fi 連字的 i（#678）；
    - `source/pdf/pdf-type3.c`（#629）：1.28 把不是標準名稱、以 `g` 開頭的字形名稱當成十六進位的 TrueType 字形編號（為了舊版 Ghostscript 產生的 TrueType 子集，`g0024` 是 `A`），Type3 字型用 `/g32` 這類十進位字元碼命名時就擷取成別的字。Type3 字型不再套用這條推測，和 1.27.2 一樣：字元碼 32～126 沒有標準名稱時，就當成 ASCII；其他字型照舊；
  - tiling pattern 的兩個上限（#550），也是我們自己寫的（上游的 1.28.x 與 master 到 2026-11-22 都還沒有）。碰到上限的頁面馬上以 `FZ_ERROR_LIMIT` 失敗，不必等 worker 30 秒的繪製時限；找不到未修正、也找不到修正後的寫法時，建置失敗：
    - `source/fitz/draw-device.c` 的 `fz_draw_end_tile`：1.28 會把在頁面上移動不到 1/16 像素的步距加倍，但格子大、步距小時，每重複一次仍要貼一次整格。進迴圈之前先估計要畫多少（像素 + 8 × 列數 + 64 × 重複次數；權重都低於最便宜的情況、也就是全透明格子量到的成本），超過 2^38 就拒絕。被拒絕的 pattern 在開發機上估計至少要畫 45 秒，本來就會撞到 30 秒的時限。反過來，沒被拒絕的仍可能畫很久，例如縮圖的小倍率與不透明的格子，由下面的期限擋下；
    - `source/pdf/pdf-op-run.c` 的 `pdf_show_pattern`：pattern 的資源裡有混合模式（或裝置要求不用 tile）時，MuPDF 每重複一次就把 pattern 的內容跑一次，這條路沒有任何步距的保護。重複超過 2^26 次就拒絕：內容是空的，在開發機上每次也要 1.4 µs，2^26 次至少 90 秒；
    - 期限（#672）：估計擋不下的，兩個迴圈都看經過的時間，超過 10 秒就同樣以 `FZ_ERROR_LIMIT` 停下。時間記在 `fz_draw_device` 與 `pdf_run_processor` 上，同一個裡的圖樣合併計算；貼格子的迴圈約每 1600 萬像素看一次時鐘（跨圖樣累計），跑內容的迴圈每次重複之前看。`fz_run_display_list` 與字形快取（`draw-glyph.c`）本來會吞掉錯誤、畫一半就當成完成，現在放行這一個錯誤，其他錯誤照舊。內容只是記進 display list 時不套用期限：Type3 字型就是這樣載入的，載入失敗會默默換成別的字型；編輯頁面文字與建立 PDF 時的檢查也是。代價是要 10 秒以上才畫得完的圖樣也會被拒絕，而且結果會隨電腦快慢而不同（負責人 2026-12-27 決定）。這些仍可能等到 worker 30 秒的時限：頁面內容、每個註解、每個表單欄位與每個 Type3 字形各算各的 10 秒，好幾個都慢但都沒超過時會加起來；載入很慢的 Type3 字型；單獨一次重複就要跑很久的內容。擷取文字與搜尋也會跑內容，遇到同樣的期限時回報 `corrupted`；
    - worker 把繪製時的 `FZ_ERROR_LIMIT` 回報成 `LimitExceeded`（`crates/pdf_worker/src/serve.rs` 的 `render_error_code`）；
  - `mupdf-sys/msbuild.rs` 連結 `advapi32`；
  - 內容過濾的安全包裝（#748，ADR 0036「fork」，給編輯頁面上原有的文字用），沒有改 MuPDF 的原始碼：
    - `PdfPage::filter_text`（`src/pdf/text_filter.rs`）以 `pdf_filter_page_contents` 與 `pdf_new_sanitize_filter` 過濾頁面的內容，`pdf_sanitize_filter_options` 的 `text_filter` 逐字問 Rust 的回呼要留下還是移除。和 `pdf_redact_page` 不同，同一區的連結與註解都留著（`pdf_redact_page` 一定刪掉連結與 FreeText 註解，POC #725 的 C.6）；
    - 回呼拿得到這個字的 Unicode、字框、文字矩陣與 CTM、換到 `TextPage` 座標的四邊形、文字繪製模式（`Tr`，MuPDF 1.28 本來就傳給 `text_filter`）與填色、描邊的不透明度，以及在不在 Form XObject 裡。`is_invisible` 照 MuPDF 自己遮蔽隱形文字的規則（`pdf_redact_invisible_text_filter`）：模式 3，或不透明度 0 的填色、描邊；模式 4～7 會裁切，一律不算看不見；
    - 選項照 C 的 `pdf_filter_options`（`recurse`、`instance_forms`、`ascii`、`no_update`、`newlines`），預設和 MuPDF 的遮蔽一樣只開 `instance_forms`：Form XObject 為這一頁另外複製一份再過濾，其他用到同一個表單的頁不受影響。`recurse` 與 `instance_forms` 同時開時拒絕（`pdf_filter_type3` 以 `assert` 排除這個組合）；
    - C 的膠水在 `mupdf-sys/wrapper/pdf_text_filter.c`：替每個內容串流建立一個 sanitize filter（頁面自己的最先建立，所以分得出 Form XObject）；回呼 panic 時由 Rust 端以 `catch_unwind` 接住，再由 C 端丟出 `FZ_ERROR_ABORT`，過濾在改頁面之前停下，`longjmp` 不會穿過 Rust 的呼叫框架，錯誤以 `Error::MuPdf` 回傳；
    - 測試在 fork 的 `tests/test_text_filter.rs`；這個 repo 的 `crates/pdf_worker/tests/text_filter.rs` 確認移除一行字之後同一區的連結還在，並以 `pdf_redact_page` 做負向對照。
  - 圖層與註解的安全包裝（#442；#445，ADR 0035 的選項 5），沒有改 MuPDF 的原始碼：
    - `PdfDocument::count_layer_config_ui`、`layer_config_ui_info`、`toggle_layer_config_ui`（`src/pdf/layer.rs`）包裝 `pdf_count_layer_config_ui`、`pdf_layer_config_ui_info`、`pdf_toggle_layer_config_ui`：目前圖層設定的介面清單，也就是 MuPDF 讀 `/Order`、`/RBGroups`、`/Locked` 得到的標題、核取方塊與選項按鈕，以及各項在樹裡的深度。`layer_config_ui_info` 回傳自己的 Rust 結構（`LayerConfigUiEntry`：文字、深度、種類、是否顯示、是否鎖定），文字當場複製出來，不留 MuPDF 的指標。切換只改 MuPDF 記憶體裡的狀態，畫頁面時照這個狀態，檔案不變；選項按鈕打開時關掉同一組的其他圖層，標題與鎖定的項目切換了也不變；
    - `PdfAnnotation::set_hidden_for_editing`、`is_hidden_for_editing` 包裝 `pdf_set_annot_hidden_for_editing`、`pdf_annot_hidden_for_editing`：MuPDF 畫註解時（`pdf_process_annot`）略過這個註解，所以頁面、縮圖與匯出的圖片都沒有它。旗標和 `/F` 無關，只在記憶體、只在這個已載入的註解上：不寫進檔案；頁面還有任何參照時再載入同一頁，拿到的是同一個註解，旗標還在；所有參照都釋放之後再載入，就沒有了；
    - C 的膠水在 `mupdf-sys/wrapper/pdf_document.c` 與 `pdf_annot.c`，每個呼叫都在 `fz_try` 裡。圖層的索引在 C 端先和 `pdf_count_layer_config_ui` 比對，Rust 端也再檢查一次，超出範圍回傳 `Error::InvalidArgument`，不會碰到 MuPDF 的陣列；
    - 測試在 fork 的 `tests/test_layer_config.rs`（巢狀標題、選項按鈕的群組、鎖定、UTF-16 的名稱、超出範圍的索引、沒有 `/Order` 或壞掉的設定、`/Order` 參照自己）與 `tests/test_annot_hidden_for_editing.rs`；這個 repo 的 `crates/pdf_worker/tests/layers_and_hidden_annotations.rs` 在語料的圖層範例上切換圖層、隱藏註解，並確認存檔的檔案還是原來的狀態。
  - 遮蔽時拿掉標記內容裡直接寫的替代文字（#803，ADR 0038），是我們自己寫的 MuPDF 修補（上游的 1.28.x 與 master 到 2026-12-08 都沒有可以插手的地方）；和上面的修補一樣，找不到未修正、也找不到修正後的寫法時，建置失敗：
    - `source/pdf/pdf-op-filter.c`：sanitize filter 多一個旗標。旗標打開時，`BDC` 與 `DP` 的運算元若是直接寫在內容裡的屬性字典（`/Span <</MCID 0 /ActualText (...)>> BDC`），往下傳的是拿掉 `/ActualText`、`/Alt`、`/E` 的複本，其他鍵（`/MCID`、`/Lang`、`/OC` 等）都留著；具名的屬性（`/Span /MC0 BDC`，字典在 `/Resources /Properties`）照原樣傳，由 worker 的 `redaction_alt_text.rs` 處理（#809）。新的 `pdf_new_sanitize_filter_strip_marked_content_alt_text` 建立打開旗標的 filter；
    - `source/pdf/pdf-clean.c`：新增 `pdf_redact_page_strip_marked_content_alt_text` 與 `pdf_apply_redaction_strip_marked_content_alt_text`，和 `pdf_redact_page`、`pdf_apply_redaction` 一樣遮蔽，只是 filter 清單換成上面那個，所以遮蔽時另外複製的 Form XObject 也一樣拿掉。原來的兩個函式不變，也沒有改任何公開的 struct（膠水與 bindgen 讀的是沒修補的標頭，新函式在 `mupdf-sys/wrapper/pdf_marked_content.c` 宣告）；
    - Rust 端：`PdfRedactOptions` 多一個 `remove_marked_content_alt_text`（預設關），`PdfPage::redact_with_options` 與 `PdfAnnotation::apply_redaction_with_options` 依它選用新的函式。worker 的 `APPLY` 打開它；
    - 唯讀的讀取：`PdfPage::inline_marked_content_alt_text`（`src/pdf/marked_content.rs`，膠水同在 `pdf_marked_content.c`）用 MuPDF 的直譯器讀頁面的內容與它畫的 Form XObject，回報直接寫在 `BDC`、`DP` 屬性字典裡的 `/ActualText`、`/Alt`、`/E`（鍵、字串或非字串、在第幾層表單），不改文件；畫自己的表單只在第一次進去時讀。表單巢狀深度、進入表單的次數與回報筆數都有上限，超過就以 `FZ_ERROR_LIMIT` 失敗，不會回傳變短的清單；直譯器跳過的語法錯誤另外計數。worker 的 `redaction_alt_text::inline_alt_text` 用和 `ResourceWalk` 一樣的上限（深度 32、表單 10,000 次）加上 100,000 筆，碰到上限或有語法錯誤都回報 `TooComplex`；遮蔽後的檢查（B2-20）經由 `collect_alt_text` 逐頁呼叫它，任一頁出錯則記成未檢查完並繼續讀下一頁；
    - 拿掉與讀取走同樣的內容：頁面自己的內容串流，以及從那裡畫的 Form XObject（任何深度）。pattern、soft mask、Type 3 字形與註解外觀都不在內，MuPDF 的遮蔽本來就不改寫它們；
    - 測試在 fork 的 `tests/test_marked_content_alt_text.rs`（三個鍵、`DP`、其他鍵留著、`#54` 跳脫的鍵名、具名屬性不動、兩層表單、單一遮蔽註解、沒開選項的負向對照、讀取的上限與循環，以及兩邊走法可能分歧的樣本：表單畫兩次、在空的剪裁區裡、沒畫、在關掉的圖層裡、沒有自己資源的表單再畫表單，存檔後檔案裡留下替代文字的，正好是讀取讀得到的）。畫自己的表單會讓 MuPDF 的遮蔽以 `exception stack overflow!` 失敗（有沒有開選項都一樣，上游原本的行為），測試也記下來；這個 repo 的 `crates/pdf_worker/tests/redaction_alt_text_poc.rs` 的 A1a、A1b、A1c、A3、A6 確認 worker 遮蔽存檔之後檔案裡沒有這些替代文字。
  - 字型名稱（#858）：`Font::name()` 原本以 `CStr::to_str().unwrap()` 讀 MuPDF 的字型名稱，名稱不是 UTF-8 就 panic。MuPDF 把 PDF 字型的 `/BaseFont` 原樣複製進 `char name[32]`，舊的中文檔案常用 Big5 或 GBK 寫名稱，31 bytes 的上限也可能切在一個字中間。現在 `name()` 把這些位元組換成 U+FFFD，回傳 `Cow<str>`；新增的 `name_bytes()` 給 MuPDF 留下的原始位元組，比對字型時用它（`crates/pdf_worker/src/engine/edit_text.rs`）。測試在 fork 的 `src/font.rs`（切在字中間的名稱）與這個 repo 的 `edit_text.rs`（Big5 名稱、切在字中間的名稱）。
  - 表單腳本的安全包裝（#907，#238 的第一步，ADR 0021），沒有改 MuPDF 的原始碼：
    - `PdfDocument::field_event_keystroke`、`field_event_format`、`field_event_validate`、`field_event_calculate`（`src/pdf/form_scripts.rs`）包裝 `pdf_field_event_keystroke`、`pdf_field_event_format`、`pdf_field_event_validate`、`pdf_field_event_calculate`：輸入舊值、變動與選取範圍或候選值，回傳自己的 Rust 結構（`KeystrokeEventResult`、`ValidateEventResult`、`Option<String>`）；所有字串在 C 端以 `malloc` 複製出來並由 Rust RAII 釋放，不留指向 MuPDF 記憶體的指標。每個呼叫在 C 端先驗證欄位物件屬於同一份文件、尚未刪除、為字典且 `/FT`（含繼承）為有效欄位種類，不符合則以 `FZ_ERROR_ARGUMENT` 回傳 `Error::MuPdf`；
    - `PdfDocument::set_doc_event_handler`、`clear_doc_event_handler` 包裝 `pdf_set_doc_event_callback`，把 `PDF_DOCUMENT_EVENT_ALERT`、`PRINT`、`LAUNCH_URL`、`MAIL_DOC`、`SUBMIT`、`EXEC_MENU_ITEM` 轉成固定的 Rust 列舉 `PdfDocEvent`（不傳原始訊息、URL 或選單字串，不對外執行任何動作）。Rust 回呼與解構函式的 panic 由 `catch_unwind` 接住，轉回 C 端記錄旗標並拋出 `FZ_ERROR_ABORT`，`longjmp` 不穿過 Rust 的呼叫框架；`enable_js`、`calculate_form` 與四個欄位事件結束後皆檢查旗標，避免 JS 的 `try/catch` 吃掉 panic；
    - C 的膠水在 `mupdf-sys/wrapper/pdf_form_scripts.c`（以及 `internal.h`、`pdf_document.c` 的 panic 檢查），每個呼叫都在 `fz_try` 裡，例外照 `ffi_try!` 變成 `Error::MuPdf`。沒有編入 `js` 功能時照樣編譯，驗證欄位後回傳無動作／空結果（worker 的 `js` 功能在 #907 尚未打開，仍由 `javascript_is_compiled_out` 守住）；
    - 測試在 fork 的 `tests/test_form_scripts.rs`（開 `js`：計算 `15 + 25 = 40` 與格式化 `40.00`、按鍵與驗證拒絕／改寫、文件事件轉固定列舉、回呼 panic 轉 `Error::MuPdf`、腳本例外／語法錯誤／無窮迴圈安全終止、非欄位與已刪除／跨文件物件回傳錯誤；不開 `js`：全部 API 編譯通過且回傳無動作結果）與 `src/pdf/form_scripts.rs` 單元測試（6 種文件事件含 `Submit` 與未知事件、空指標拒絕、Drop panic 攔截）。
  - 裝置收到的名稱（#928）：`src/device/native.rs` 原本以 `CStr::to_str().unwrap()` 讀 MuPDF 交給裝置的圖層名稱、結構標籤與替代文字，不是 UTF-8 就 panic；panic 發生在 `extern "C"` 的回呼裡，行程會直接結束。`Page::drawings`（匯出 Word 保留版面用它找框線）會呼叫它們，舊的中文檔案常用 Big5 或 GBK 命名圖層與標籤。現在把這些位元組換成 U+FFFD，空指標當成空字串，寫法和上游 mupdf-rs `ffaf28f5` 一樣。測試在 fork 的 `tests/drawings.rs` 與這個 repo 的 `crates/pdf_worker/tests/docx.rs`。
  - 註解外觀的上限（#928），是我們自己寫的 MuPDF 修補（上游的 1.28.x 與 master 到 2026-12-25 都沒有）；和上面的修補一樣，找不到未修正、也找不到修正後的寫法時，建置失敗。`source/pdf/pdf-appearance.c` 替沒有外觀的註解畫外觀時，有三個迴圈的步距或次數直接來自檔案。現在每個註解有固定的額度，遠高於一般頁面用得到的；超過時那個註解畫得比較簡單，不會拒絕。這是每個註解的上限，不是整頁的上限；整頁的時間仍由 worker 的逾時把關：
    - 波浪線：每個註解最多 262,144 個折點，不夠畫的那一段改成直線；
    - 雲形邊框：每個註解最多 65,536 個弧，不夠畫的那一邊只留兩端的弧；
    - 格狀（comb）文字欄位：`/MaxLen` 超過 4,096 時不畫分隔線。
  - 結構樹修補的記憶體外洩（#963），也是我們自己寫的一行 MuPDF 修補（上游的 1.28.x 與 master 到 2026-12-26 都沒有）：父層樹（`/ParentTree`）列出的結構元素沒有 `/P` 時，`source/pdf/pdf-struct.c` 的 `check_num` 會補一個指向根的連結，但沒有放掉自己手上的參照，每補一處漏 24 位元組。把那一行的 `pdf_dict_put` 換成 `pdf_dict_put_drop`。偵測表單欄位、匯出 Word 保留版面（都用 Rust 裝置）與編輯文字（建立顯示清單）會走到；一般的頁面渲染不會。找不到未修正、也找不到修正後的寫法時，建置失敗。
  - 文字頁面節點的對齊（#882）：`mupdf-sys/build.rs` 對每個平台定義 `FZ_POINTER_ALIGN_MOD=8`。GCC 與 Clang 在 x86-64 上建置時，MuPDF 預設只對齊到 4 位元組；開 `COLLECT_STRUCTURE` 或 `SEGMENT` 時，結構名稱後面的節點就沒有對齊，而 `mupdf` crate 的迭代器會對它們建立參考，這是未定義行為。Windows 的 MSVC 建置本來就是 8，app 不受影響。
  - 內容過濾與擷取文字的五個上游修正（MuPDF 1.28.7 都還沒有；標 master 的到 2027-01-01 還不在 1.28.x）；找不到未修正、也找不到修正後的寫法時，建置失敗：
    - `4b85a3e5`（master，2026-12-11）：`source/pdf/pdf-op-filter.c` 的 `filter_show_char` 算出的字框一定是合法的矩形；
    - `ab8c1a1b`（master，2026-12-02，PyMuPDF issue 5201）：同一個檔案的 `filter_string_in_segments` 拿掉字串中間的一個字之後，後面的字留在原位，不會往前補上空出來的位置；
    - `37d283e0`（master，2026-10-26）：同一個檔案的 `segment_to_array`，有水平縮放（`Tz`）的 `TJ` 也一樣；
    - `63e3525a`（master，2026-11-10）：同一個函式遇到不能反轉的文字矩陣時改為警告，除錯建置不會中止。另外兩處是我們自己寫的：很小的文字矩陣（配很大的字級）也反轉，上游把它當成不能反轉；拿掉旋轉文字因捨入誤差而中止除錯建置的兩個 `assert`；
    - `148b7226`（1.28.x，2026-12-02）的 `source/fitz/stext-device.c`：沒有分解方式的相容字形（例如 U+FDE2、U+FB07）照原樣擷取。同一個 commit 對 XML 輸出的修改我們沒有用到，不套。
  - 套用遮蔽時也看字實際畫在哪裡，是我們自己寫的（上游的 1.28.x 與 master 到 2026-12-31 都沒有）：字寬來自檔案，不一定和字形相符。`filter_show_char` 先照上游用字寬算的字框問一次；那個字框不像是字畫的地方時，再用字形畫出的範圍問一次，任一次碰到遮蔽範圍就移除，所以只會多移除、不會少移除。Type3 字型量字形的內容，不用檔案寫的 `d1` 範圍；其他字型有逐字的範圍時用 `fz_bound_glyph`，沒有時量外框 `fz_outline_glyph`，因為前者這時會回傳整套字型的範圍。只有 #803 的 `pdf_redact_page_strip_marked_content_alt_text` 用的過濾會這樣做，worker 套用遮蔽一律走它；`PdfPage::filter_text`（#748）每個字仍然只問一次。
- **已移除的建置期修補**：OpenJPEG（#539）與 lcms2（#562）的修正已經在 1.28.6 內附的版本裡，建置期修補已經拿掉。
- **舊分支保留**：`v0.8.0-bundled-fixes`（`1989036c0019c1b7f23ccf075024e3997a66c1bc`）保留不動。
- 根目錄與 `fuzz/` 的 `Cargo.toml` 以 `[patch.crates-io]` 指向同一個 `rev`（`23cf2c6f7f1d227a60c6b4cecaa6f3abc69447bc`），`deny.toml` 的 `allow-git` 允許此 repository。
- **什麼時候可以拿掉 fork**：MuPDF 內附的 Tesseract 到 5.5.4 以上時，Tesseract 的修補與上面的檢查都拿掉；MuPDF 內附的 FreeType 到 2.15.0 以上時，FreeType 的修補拿掉；crates.io 上的 `mupdf`、`mupdf-sys` 也帶了這樣的 MuPDF 時，在升級的 PR 裡刪除兩個 `Cargo.toml` 的 `[patch.crates-io]` 與 `deny.toml` 的 `allow-git`，這一節改回 crates.io。
  - fork 也以 `FZ_ENABLE_MD=0` 關掉 Markdown 讀取器（#572）：crates.io 的 `mupdf-sys` 也要能關掉它，才能拿掉 fork，否則 `markdown_reader_is_compiled_out` 會失敗。
  - 文字擷取的修補（#628、#629、#638、#678）也要上游修好才能拿掉，否則 `crates/pdf_worker/tests/text.rs` 的 `text_that_is_drawn_and_clipped_comes_out_once`、`a_text_object_that_clips_and_then_draws_keeps_its_clip`、`a_clipped_glyph_that_stands_for_two_letters_gives_both` 與 `glyph_names_give_the_characters_they_stand_for` 會失敗。
  - tiling pattern 的上限（#550）也要上游有同樣的保護才能拿掉，否則 `crates/pdf_worker/tests/render_error.rs` 的 `tiling_patterns_that_cannot_finish_report_limit_exceeded_at_once` 會逾時失敗；期限（#672）也一樣，否則同一個檔案的 `tiling_patterns_that_take_too_long_are_stopped` 會失敗。
  - 節點的對齊（#882）要等上游在每個平台都對齊到 8，或 `mupdf` crate 不再對節點建立參考，否則 `crates/pdf_worker/tests/stext_alignment.rs` 在 Linux 的除錯建置會失敗。
  - 內容過濾的包裝（#748）也要上游的 `mupdf` crate 有同樣的 API 才能拿掉，否則 `crates/pdf_worker/tests/text_filter.rs` 編譯不過。
  - 圖層與註解的包裝（#442、#445）也一樣，否則 `crates/pdf_worker/tests/layers_and_hidden_annotations.rs` 編譯不過。
  - 標記內容替代文字的修補（#803）也要上游有同樣的選項才能拿掉，否則 worker 編譯不過（`APPLY` 用了 `remove_marked_content_alt_text`），`crates/pdf_worker/tests/redaction_alt_text_poc.rs` 的 A1a、A1b、A1c、A3、A6 也會失敗。
  - 裝置名稱的修正（#928）要等 crates.io 上的 `mupdf` 帶有上游 `ffaf28f5`；註解外觀的上限（#928）要等上游有同樣的保護，否則 `crates/pdf_worker/tests/annotation_appearance.rs` 會失敗。
  - 結構樹修補的記憶體外洩（#963）要等上游修好，否則 `Fuzz (read_document)` 會在 `tests/corpus/malformed/structure-elements-without-parent.pdf` 失敗。
  - 內容過濾與擷取文字的五個上游修正，1.28.8 或之後的版本有了就拿掉；只拿掉 `ab8c1a1b` 或 `37d283e0` 的話，`engine/redaction.rs` 的 `the_letters_after_a_removed_one_stay_where_they_are` 會失敗。套用遮蔽時看字實際畫在哪裡的修補要留著，拿掉的話同一個檔案的 `glyphs_are_removed_whatever_advance_the_file_gives_them` 與 `a_type3_glyph_is_measured_whatever_its_font_says` 會失敗。
  - `TextLine::direction`（存檔後的檢查用來知道一行字往哪裡寫）也要上游的 `mupdf` crate 有同樣的方法。
  - 表單腳本的包裝（#907，給 #238 用）也要上游的 `mupdf` crate 有同樣的欄位與文件事件安全 API 才能拿掉。
- **之後要升到更新的 1.28.x**：在分支加 commit 改 gitlink；檢查建置輸出（`<run>/output`）沒有 `Unable to patch`；Tesseract 與 FreeType 的差異和這裡寫的相同；照 #561 的規則更新 `bundled-libraries.md`，並由 Claude Code 私下對照已知問題；加上 `needs-security-review`。

## 編譯期功能

`crates/pdf_worker/Cargo.toml`：`default-features = false, features = ["base14-fonts", "bundled-fonts-droid", "epub", "html", "svg", "xps"]`（後四個是 B3-03 加的，見 [create-pdf.md](create-pdf.md)）。

| 功能 | 狀態 | 說明 |
|---|---|---|
| JavaScript（`js`） | **關閉** | 以 `FZ_ENABLE_JS=0` 編譯，MuPDF 的腳本支援只剩空殼。測試 `javascript_is_compiled_out` 在測試碼中刻意呼叫 `enable_js()`，確認 `is_js_supported()` 仍為 false。正式程式碼不得呼叫 `enable_js`（ADR 0001 的表單腳本沙盒日後另行評估） |
| Markdown（`FZ_ENABLE_MD`） | 關閉 | 1.28 新增，會依內容猜格式；worker 不需要；由 `markdown_reader_is_compiled_out` 確認 |
| 標準 14 字型（`base14-fonts`） | 開啟 | 沒有它，使用未嵌入標準字型（Helvetica 等）的 PDF 會顯示成空白 |
| Droid CJK 備援字型（`bundled-fonts-droid`） | 開啟 | 見下方「CJK 字型」 |
| HTML、EPUB、SVG、XPS（`html`、`epub`、`svg`、`xps`） | 開啟（B3-03） | 「從檔案建立 PDF」要讀的格式。每一項就是 worker 沙盒裡多一個解析器，所以有 fuzz 目標（`create_pdf`）與惡意樣本；轉換是唯一有意用到它們的地方。**開啟文件時仍然只收 PDF**：worker 要求 `%PDF-` 檔頭、以 PDF 的 MIME 開啟，結果不是 PDF 文件就拒絕。但 MuPDF 也看內容選讀取器，所以一個同時有 `%PDF-` 檔頭又是 EPUB／XPS 的混合檔，理論上會先被這些讀取器解析一部分才被拒絕；原本就編進來的 Office、txt、fb2、mobi 讀取器早就是這樣，風險在沙盒內，`open_document` 的 fuzz 目標涵蓋這條路。評估與理由見 [create-pdf.md](create-pdf.md) |
| CBZ、圖片文件（`cbz`、`img`） | 關閉 | 「把圖片當成文件開啟」不需要：建立 PDF 時圖片是以 `Image` 加進頁面，與這兩個開關無關 |
| Tesseract OCR | Windows 上一律建置 | `tesseract` 功能只影響 make 建置；Windows 的 Visual Studio 方案一律以 `HAVE_TESSERACT` 編譯 MuPDF（見下方的注意）。OCR 見 ADR 0015 |
| DOCX 輸出、Brotli | 關閉 | 不在 MVP。匯出 Word（B3-02）沒有用 MuPDF 的 DOCX 寫出器：繫結的 `DocumentWriter` 只收檔案路徑，worker 沒有路徑（ADR 0008）；改由 worker 以結構化文字自己組出 `.docx`，見 [docx-export.md](docx-export.md) |
| 系統字型（`system-fonts`） | 關閉 | worker 在沙盒中不讀取系統的字型檔 |
| Noto、SIL 字型（`bundled-fonts-noto`、`bundled-fonts-sil`） | 關閉 | 非 CJK 文字系統的備援字型，目前不需要 |

## CJK 字型

PDF 可以使用中日韓字型而不嵌入它（例如只寫 `/BaseFont /MingLiU` 與 CNS1 字元集）。這時 MuPDF 需要一個替代字型；**找不到就無法載入這個字型**：那段文字既畫不出來，也抽取不到，所以搜尋也找不到。

- **決定**：打包 Droid CJK 備援字型（DEC-03，[#31](https://github.com/winner0988/Pdf-reader/issues/31)，負責人 2026-09-24 決定）。
- **來源與授權**：
  - `mupdf-fonts-droid` crate，與 `mupdf` 同一個 repo、同一版本；
  - 字型本身是 Droid Sans Fallback，Apache-2.0。
  - 發布安裝檔時，第三方授權聲明要包含它（ADR 0011）。
- **運作方式**：
  - `mupdf` crate 建立 context 時就向 MuPDF 註冊字型回呼；
  - 需要 CJK 字型時，從編進 `pdf_worker.exe` 的資料提供，**不讀取任何檔案**，所以 worker 的沙盒不需要任何例外。
- **代價**：
  - crate 內含 DroidSansFallback（3.6 MB）與 DroidSansFallbackFull（5.1 MB）兩個字型，`pdf_worker.exe` 因此從 7.2 MB 增加到 15.9 MB；
  - 安裝檔以 LZMA 壓縮，兩個字型壓縮後約 1.8 MB。
- **沒有選擇**：
  - 系統字型：worker 要讀取 `C:\Windows\Fonts`，不同電腦的顯示也會不同；
  - 先不處理：中文使用者常見這類 PDF。
- **測試**：`crates/pdf_worker/tests/fonts.rs` 以 `benign/mixed-text-zh-en.pdf` 確認中文可以搜尋，且字形區域確實有筆畫。

注意：Windows 上 `mupdf-sys` 用 MSBuild 建置 MuPDF 的 Visual Studio 方案，會編譯方案內所有第三方函式庫的原始碼，這主要影響建置時間。Cargo feature 以 `FZ_ENABLE_*` 決定 MuPDF 是否使用它們，未被參照的程式碼不會連結進執行檔，但 **Tesseract 與 Leptonica 例外**：

- 方案一律以 `HAVE_TESSERACT`、`HAVE_LEPTONICA` 編譯 MuPDF，沒有 `FZ_ENABLE_*` 可以關閉；
- release 的 `pdf_worker.exe` 因此包含它們：Tesseract 與 Leptonica 原始碼被編譯連結進 worker；
- worker 在 B2-10 實作 OCR 後，由 `crates/pdf_worker/src/ocr.rs` 宣告並呼叫 Tesseract C API 與 `fz_set_leptonica_mem`（ADR 0015）；MuPDF 內建的 `tessocr` 裝置與 PDF OCR 輸出器則未被呼叫；
- ADR 0015 採用的 OCR 就是使用這一份。

## 建置需求（Windows）

| 工具 | 用途 |
|---|---|
| Visual Studio Build Tools（C++ 桌面開發） | MSBuild 建置 MuPDF；VS 2019 用 v142、VS 2022 用 v143 工具組（自動偵測） |
| LLVM（`winget install LLVM.LLVM`） | bindgen 需要 libclang；另外用 clang-cl 編譯 `mupdf-sys` 的小型 C wrapper |

`.cargo/config.toml` 設定了三個環境變數（可被系統環境變數覆寫）：

- `CC_x86_64_pc_windows_msvc` → clang-cl：`mupdf-sys` 的 wrapper 使用空初始化子 `{}`，VS 2019 的 C 編譯器（MSVC 14.29）不接受，clang-cl 在任何 VS 版本下都能以 MSVC ABI 編譯。
- `CLANG_PATH`、`LIBCLANG_PATH`：讓 bindgen 使用 clang 自己的標頭檔。若 LLVM 不在 `PATH` 上，bindgen 會默默改用 MSVC 的 C 標頭檔，缺少 `max_align_t`，導致 `mupdf` crate 編譯失敗。

路徑是 LLVM 的預設安裝位置，GitHub 的 Windows runner 也在同一位置。

## 建置時間

| 情境 | 時間 |
|---|---|
| 負責人的電腦，乾淨建置 `mupdf-sys`（debug） | 約 2 分 30 秒 |
| 負責人的電腦，只改 `pdf_worker` 後重新建置 | 約 1 秒 |
| CI `Rust (Windows)`，無快取 | 見 PR 說明 |

CI 由 `Swatinem/rust-cache` 快取 `target/`（含 MuPDF 建置結果），`Cargo.lock` 不變時不會重建 MuPDF。

## 目前的 API（`crates/pdf_worker/src/engine.rs`）

- `PdfDocument::from_bytes`：檢查前 1024 bytes 內有 `%PDF-`（否則 `NotPdf`）；加密文件回傳 `Encrypted`（MVP 不支援）。
- `page_count`、`page_size`（point，未旋轉）。
- `render(index, scale, rotation)`：縮放 0.01～64、旋轉 0／90／180／270（順時針）；**在 MuPDF 配置記憶體之前**先以頁面尺寸估算點陣圖大小，超過 4096 × 4096 像素就拒絕；輸出不透明 RGBA8（與 IPC 合約一致）。
- MuPDF 的 FFI 幾乎全部封裝在 `mupdf` crate 內；workspace 的 `unsafe_code = "deny"` 維持有效。唯一的例外是 `crates/pdf_worker/src/owner_password.rs`（#88）：
  - 繫結不說是哪一個密碼開啟了文件，所以這裡以 `mupdf-sys`（與 `mupdf` 同一版本，沒有自己的 feature）另開一次文件，呼叫 `pdf_authenticate_password`；
  - 為了讓 MuPDF 的錯誤（long jump）絕不穿過 Rust 的呼叫框架：開檔經由 `mupdf-sys` 會捕捉錯誤的 C wrapper；其他呼叫都在這個模組自己的 context 上，沒有任何 `fz_try` 區塊，MuPDF 遇到錯誤會直接結束行程而不是跳躍；
  - `FZ_VERSION` 不在 `mupdf-sys` 的繫結中，所以版本寫在程式碼裡。升級 MuPDF 時若沒有更新，MuPDF 不會建立 context，擁有者密碼的測試會失敗。

## 尚未解決

- **worker 隔離**：本文件只涵蓋引擎本身；行程隔離、handle 交付與沙盒見 MVP-04。
