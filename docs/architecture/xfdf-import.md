# 從 XFDF 匯入註解（B5-10）

工作卡 [#447](https://github.com/winner0988/Pdf-reader/issues/447)；規格與設計決策見 [ADR 0033](../adr/0033-xfdf-import.md)。另見 [xfdf-export.md](xfdf-export.md)、[annotations.md](annotations.md) 與 [crash-recovery.md](crash-recovery.md)。

從外部提供的 ISO 19444-1 XFDF 檔案安全解析註解，並以應用程式自有的建立函式將註解新增到目前開啟的 PDF 文件中，支援單步復原／重做與當機還原。

## 信任邊界與流程

```mermaid
sequenceDiagram
  participant F as 前端
  participant M as 主行程
  participant W as 這份文件的 worker
  F->>M: pick_xfdf_import { doc }
  M->>M: 作者禁止註解時拒絕（MVP-19）
  M->>M: 系統開啟對話框（僅 *.xfdf）
  alt 使用者取消
    M-->>F: Cancelled
  else
    M->>M: 於開啟的 handle 檢查為一般檔案且 ≤ 16 MiB，最多讀 16 MiB + 1 bytes
    M->>W: ParseXfdf { bytes }
    W->>W: quick-xml（#![forbid(unsafe_code)]、非遞迴、拒 DOCTYPE/實體、僅 UTF-8）
    W->>W: 依各頁 CTM 轉換座標並對應最接近樣式（不改文件）
    W-->>M: XfdfParsed (ParsedXfdfOutcome)
    M->>M: Validate 回應、比對 <f href> 與目前檔名
    opt 有文字方塊
      M->>W: PrepareTextBoxes（每批 ≤ 200）
      W-->>M: TextBoxModel 陣列
    end
    M->>M: 以復原日誌 JSON 格式（含 2x 十六進位字型子集）算整次大小 ≤ 3 MiB
    M->>M: 保管於文件 Imports 表並記錄 base_edit_count
    M-->>F: Ready { import, count, styleAdjusted, skipped, sourceName, documentName, nameMismatch } / Empty / Refused
    opt 使用者在確認對話框按「匯入」
      F->>M: apply_edit { doc, edit: ImportAnnotations { import } }
      M->>M: 檢查 base_edit_count 未變動、合入復原日誌 ≤ 4 MiB
      M->>W: Edit (WorkerEdit::ImportAnnotations { items })
      W->>W: 逐一以應用程式建立函式重建外觀（不帶作者、時間、動作或外部外觀）
      W-->>M: Edited
    end
  end
```

- **前端零路徑、零原始資料**：前端只取得不透明的 `AnnotationImportId`、將匯入數量、樣式調整數量、各類略過計數，以及清理過的來源檔名與目前文件顯示名稱。
- **解析結果只對當時文件有效**：主行程記下解析當下的 `base_edit_count`；若確認對話框開啟期間文件發生其他編輯，`apply_edit` 以 `InvalidArgument` 拒絕並提示重新選擇 XFDF 檔案。

## XML 解析安全規則（`crates/pdf_worker/src/engine/xfdf_import.rs`）

- 模組頂部宣告 `#![forbid(unsafe_code)]`，使用 `quick-xml =0.42.0`（`default-features = false`）事件拉取解析器，以顯式堆疊維護元素層數（不遞迴）。
- **僅接受 UTF-8**：允許 UTF-8 BOM；拒絕 UTF-16 BOM、非 UTF-8 的 XML 宣告 `encoding`，或非法 UTF-8 位元組（`UnsupportedEncoding`）。
- **拒絕 DTD 與自訂實體**：遇到 `<!DOCTYPE …>` 直接拒絕（`DocTypeForbidden`）；實體參照只允許 XML 預先定義的五個（`&amp;`、`&lt;`、`&gt;`、`&quot;`、`&apos;`）與合法 XML 1.0 字元參照（`&#…;`、`&#x…;`），其他名稱一律拒絕（`EntityForbidden`）。
- **結構與上限**：標籤必須成對、屬性不可重複、只能有一個根元素 `xfdf`（命名空間為 `http://ns.adobe.com/xfdf/` 或無命名空間）；元素深度上限 `MAX_XFDF_DEPTH`（32）；可匯入註解數上限 `MAX_SOURCE_ANNOTATIONS`（10,000）；解析時累計日誌投影大小上限 `MAX_XFDF_IMPORT_BYTES`（3 MiB）。

## 支援的 11 種註解與略過規則

- **支援種類**：`highlight`、`underline`、`strikeout`、`squiggly`、`text`（附註）、`ink`（手繪）、`stamp`（8 種標準印章名稱）、`freetext`（文字方塊，讀 `<contents>` 或 `<contents-richtext>` 純文字、`justification`、`<defaultstyle>` 與 `<defaultappearance>`）、`square`、`circle`、`line`（含箭頭；僅 `start` 為箭頭時自動對調端點）。
- **樣式對應**：顏色依 RGB 距離對應至最接近的應用程式選項；線寬對應至 1 / 2.5 / 5 pt；字級夾在 4–288 pt 並計入 `styleAdjusted`。
- **不帶入項目**：作者（`/T`）、建立與修改時間（`/CreationDate`、`/M`）、主旨（`/Subj`）、唯一名稱（`/NM`）、外觀串流（`<appearance>`、`<imagedata>`）、主動動作（`/A`、`/AA`、`/JS`）、表單欄位（`<fields>`）。
- **六類略過計數（`XfdfSkipCounts`）**：`unsupportedKind`（含不支援元素、圖片印章、非 8 種標準印章、`hidden`/`noview` 旗標）、`reply`（帶 `inreplyto`）、`pageOutOfRange`、`invalidGeometry`、`exceedsLimit`（單註解、單頁 2,000 上限或文字方塊 1,000 上限）、`fontUnavailable`。

## 上限與復原日誌算法（`src-tauri/src/imports.rs`、`recovery.rs`）

- 單檔上限：`MAX_XFDF_BYTES` = **16 MiB**（開啟 handle 後檢查並限制最多讀 16 MiB + 1 位元組）。
- 單次匯入資料上限：`MAX_XFDF_IMPORT_BYTES` = **3 MiB**，以復原日誌 JSON 格式計算：
  1. worker 解析時累計不含字型子集的日誌投影大小，超過 3 MiB 即停並回報 `TooMuchData`。
  2. 主行程為文字方塊完成批次字型準備（先比對 `font_family`，失敗時依預設字型清單與內附字型備援）後，呼叫 `recovery::import_journal_bytes` 計算該次 `StoredImport`（含每個文字方塊字型子集的小寫十六進位編碼，大小為原始子集的 2 倍）的實際 JSON 位元組數；超過 3 MiB 時整次拒絕並回報 `TooManyTextBoxes`。
  3. 套用編輯時，主行程再驗證加入既有復原日誌後總大小不超過 `MAX_JOURNAL_BYTES`（4 MiB）；超過時回報 `LimitExceeded` 並請使用者先存檔。
- 復原、重做與當機還原皆直接重播主行程保管與日誌記錄的 `PreparedXfdfAnnotation` 清單，不再重新解析 XML。
