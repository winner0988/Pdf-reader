# 從掃描器建立 PDF 與插入頁面（B7-07）

工作卡 [#689](https://github.com/winner0988/Pdf-reader/issues/689)；規格見 [ADR 0031](../adr/0031-scanning.md)（已接受）；實機驗證記錄見 [#688](https://github.com/winner0988/Pdf-reader/issues/688) 與 POC PR #758。包含「從掃描器建立 PDF」（PR #861）與「從掃描器插入頁面」兩個入口。

## 範圍

- 透過 Windows 內建的 **WIA 2.0**（`IWiaDevMgr2`、`IWiaItem2`、`IWiaTransfer`）與本機或系統已安裝的掃描器溝通，不下載或打包第三方掃描元件，也不使用 TWAIN。
- 掃描器驅動程式提供的影像位元組視為**不可信輸入**，一律送往**這次掃描專用的沙盒 `pdf_worker`** 解碼、清除中繼資料、產生縮圖與組裝 PDF；前端與主行程皆不解碼影像像素。
- **建立 PDF**：掃描完成後由主行程顯示 Windows 另存對話框（路徑不傳給前端，ADR 0008），透過寫入暫存檔後改名的方式產出新 PDF，並於新分頁開啟。
- **插入目前的文件**：從縮圖面板右鍵選單「從掃描器插入頁面…」（或命令面板）開啟同一個 `ScanDialog`（完成按鈕改為「插入」），由專用沙盒 worker 組裝出乾淨的記憶體 PDF 作為目前文件的來源檔（`SourceId`），再透過既有的 `Edit::InsertPages` 插入選取頁之後（詳見 [page-management.md](page-management.md)）。
- **不做**：預覽掃描、自動裁切、歪斜校正、數位相機／手機、雲端掃描、TWAIN、按掃描器硬體按鈕啟動 app。

## 流程

```mermaid
sequenceDiagram
  participant F as 前端（ScanDialog）
  participant M as 主行程（ScanManager）
  participant WIA as WIA MTA 執行緒（stisvc）
  participant W as 專用沙盒 pdf_worker

  F->>M: scan_list_devices()
  M->>WIA: IWiaDevMgr2::EnumDeviceInfo（MTA）
  WIA-->>M: 裝置清單（來源、色深、DPI、傳輸類型）
  M-->>F: ScanListResult

  F->>M: scan_start(裝置、來源、色彩、DPI、紙張, Channel)
  M->>WIA: 設屬性 + IWiaTransfer::Download（TYMED_FILE + BoundedStream）
  loop 每一頁
    WIA-->>M: 原始點陣位元組（≤ 64 MiB）與實際 DPI
    M->>W: ScanAddPage { bytes, dpi }
    Note over M: 取得結果後立即釋放原始位元組
    W-->>M: ScanPageAdded { 單頁乾淨 PDF, 寬高 pt, PNG 縮圖 }
    M-->>F: ScanEvent::PageAdded（縮圖 PNG，無路徑）
  end

  opt 使用者調整頁面
    F->>M: scan_rotate_page / scan_move_page / scan_remove_page
  end

  alt 建立 PDF
    F->>M: scan_create_pdf()
    M->>F: （Windows 另存對話框，建議「掃描.pdf」／「Scan.pdf」）
    loop 依序送入保留的頁面
      M->>W: ScanAppendPage { first, pdf_bytes, rotation }
    end
    M->>W: ScanWritePdf { 只能寫入的暫存檔 handle }
    W-->>M: ScanPdfWritten { bytes, pages }
    M->>M: 驗證回應、改名取代目的檔、釋放工作階段與專用 worker
    M->>M: 以新分頁開啟新 PDF
    M-->>F: ScanCreateResult { pages }
  else 插入目前的文件
    F->>M: scan_prepare_insert(doc)
    M->>M: 檢查作者權限、頁數與復原歷程上限
    loop 依序送入保留的頁面
      M->>W: ScanAppendPage { first, pdf_bytes, rotation }
    end
    M->>W: ScanBuildSource {}
    W-->>M: ScanSourceBuilt { bytes ≤ 64 MiB, pages }
    M->>M: 存入文件 Sources（合計 ≤ 128 MiB、≤ 16 份），成功後立即釋放掃描工作階段與專用 worker
    M-->>F: PagesSource { source, pages, hasLayers: false }
    F->>M: apply_edit(doc, Edit::InsertPages { at, source })
  end
```

### 插入頁面的來源保管、復原與當機復原

- **共用的組裝程式**：建立 PDF 與插入頁面在主行程共用 `append_all_pages`，在專用沙盒 worker 共用 `ScanPdfAssembler::finish_with_limit`（不複製組裝邏輯、同樣移除 `/Info` 與中繼資料）。插入模式透過 `ScanBuildSource` 直接回傳記憶體位元組，全程不寫暫存檔。
- **來源檔上限**：插入的乾淨 PDF 視同一般來源檔交給該文件的 `Sources` 保管，受 `MAX_SOURCE_BYTES`（單次 **64 MiB**）、`MAX_SOURCES_BYTES`（同一份文件未儲存來源合計 **128 MiB**）與 `MAX_SOURCES`（最多 **16 份**）限制。若超過上限，`scan_prepare_insert` 拒絕並說明（建議刪除部分頁面分批插入，或先儲存文件），且**保留對話框裡已經掃好的頁面**，讓使用者刪掉幾頁即可重試。
- **生命週期**：`scan_prepare_insert` 成功交出 `SourceId` 後，主行程立即釋放這次掃描的工作階段與專用 worker；交給文件的來源 PDF 會在存檔（`Sources::clear`）或關閉分頁時釋放。對話框取消則呼叫 `scan_close_session` 丟棄所有掃描影像。
- **復原與當機復原**：與插入其他檔案的頁面完全相同（見 [page-management.md](page-management.md) 與 [crash-recovery.md](crash-recovery.md)）——插入是一次可 `Ctrl+Z`／`Ctrl+Y` 復原與重做的 `Edit::InsertPages`；崩潰復原日誌（上限 4 MiB）放不下來源 PDF，故日誌停在 `InsertPages` 之前，當機後無法還原該次插入，日誌亦不記錄影像內容。
- **權限與簽章**：與插入其他檔案的頁面一致，需要作者允許組合或修改（`/P` bit 11 或 bit 4）；已簽章的文件可插入頁面，存檔時依既有規則以增量更新寫出。

## 上限與逾時

所有上限常數集中於 `crates/ipc_contract/src/limits.rs`（負責人 2026-12-14 決定，依 POC #758 實測）：

| 項目 | 常數 | 上限 | 強制位置 |
|---|---|---|---|
| 單頁原始影像 | `MAX_SCAN_PAGE_BYTES` | **64 MiB** | 自製記憶體 `IStream::Write` 依**實際寫入位元組**截斷，超過立即回 `STG_E_MEDIUMFULL`；worker 端再檢查一次 |
| 主行程未釋放原始資料合計 | `MAX_SCAN_BUFFER_BYTES` | **256 MiB** | `BufferBudget` RAII 預算跨頁追蹤，超過立即回 `STG_E_MEDIUMFULL`；一頁送進 worker 轉成單頁 PDF 後立即歸還 |
| 單次工作階段頁數 | `MAX_SCAN_PAGES` | **200 頁**（同 `MAX_CREATE_SOURCES`） | 主行程與 worker 雙重檢查 |
| 單頁逾時 | `SCAN_PAGE_TIMEOUT_SECS` | **300 秒** | 主行程逾時呼叫 `IWiaTransfer::Cancel`，釋放介面並丟棄遲到結果 |
| 影像像素上限 | `MAX_PIXELS` / `MAX_SIDE` | **6,400 萬畫素** / 65,535 px | worker `scan_page.rs`（A4 600 dpi 約 3,480 萬畫素，**不誤用** 1,678 萬的 `MAX_RASTER_PIXELS`） |
| 縮圖大小 | `MAX_SCAN_THUMBNAIL_SIDE_PX` / `MAX_SCAN_THUMBNAIL_PNG_BYTES` | 240 px / 1 MiB | worker 渲染並由主行程 `validate` 檢查 |
| 裝置／解析度上限 | `MAX_SCAN_DEVICES` / `MAX_SCAN_RESOLUTIONS` | 64 台 / 32 組（50–2400 dpi） | 主行程枚舉與參數驗證 |
| 插入來源上限 | `MAX_SOURCE_BYTES` / `MAX_SOURCES_BYTES` / `MAX_SOURCES` | **64 MiB** / **128 MiB** / 16 份 | worker `ScanBuildSource` 與主行程 `Documents::add_scanned_pages_source`／`Sources::add`；超限時保留掃描頁面以便刪頁分批插入 |

前端對話框同時依裝置能力過濾解析度：若裝置僅支援未壓縮格式（`supportsCompressed == false`，只有 BMP），會自動隱藏超過 64 MiB 的組合（例如 A4 600 dpi 彩色約 99.6 MiB），但 300 dpi 彩色與 600 dpi 灰階／黑白仍可選。

## WIA 2.0 實作與 POC #758 的發現

所有 COM `unsafe` 集中在 `src-tauri/src/scan/wia.rs`（每處附 `// SAFETY:` 註解），其餘工作階段控制與錯誤狀態在 `src-tauri/src/scan/mod.rs` 透過 `ScanBackend` trait 隔離以便無硬體單元測試（假來源僅於 `#[cfg(test)]` 編譯）。

實作直接反映 POC #758 在實機（eSCL / WSD / 驅動程式）上的關鍵發現：

1. **專用 MTA 執行緒**：Tauri 主執行緒為 STA，WIA 2.0 須於專用執行緒以 `CoInitializeEx(COINIT_MULTITHREADED)` 呼叫，且一律不使用 WIA 系統對話框（`IWiaDevMgr2::GetImageDlg`）。
2. **`TYMED_FILE` + 自製記憶體 `IStream`（不寫暫存檔）**：POC 實測設 `TYMED_CALLBACK` 會被驅動程式以 `E_INVALIDARG` 拒絕。改設 `WIA_IPA_TYMED = TYMED_FILE`，並於 `IWiaTransferCallback::GetNextStream` 回傳主行程自製的 `BoundedStream`（`#[repr(C)]` `IStream`），驅動程式會將影像直接寫入記憶體緩衝區，寫滿 64 MiB 或總緩衝區滿 256 MiB 即回 `STG_E_MEDIUMFULL`。主行程本身不寫任何暫存檔。
3. **明確指定點陣格式（JPEG → TIFF → BMP）**：eSCL 驅動程式預設輸出 `WiaImgFmt_PDFA`（PDF），且部分裝置不支援 PNG。每次掃描開始前以 `IEnumWIA_FORMAT_INFO` 探查，明確依序挑選 `JPEG → TIFF → BMP` 寫入 `WIA_IPA_FORMAT`，絕不接受 `PDFA`。
4. **`VT_CLSID` 的 `PROPVARIANT` 記憶體配置**：POC 第七點發現 `WIA_IPA_FORMAT` 的 `PROPVARIANT` 若將 `puuid` 指向堆疊變數，Windows `sti.dll` 內部會在屬性寫入時呼叫 `PropVariantClear` / `CoTaskMemFree` 導致 heap 損壞。因此所有 `VT_CLSID` 一律以 `CoTaskMemAlloc` 配置 `GUID`，並於 `Drop` 時透過 `PropVariantClear` 釋放。
5. **取消與逾時的阻塞處理**：呼叫 `IWiaTransfer::Cancel`（透過 Global Interface Table 跨執行緒取得代理）後，硬體仍會走完整個掃描行程（實測約 27～32 秒）才讓 `Download()` 返回。因此主行程在使用者按取消或單頁逾時時，**立即**結束前端等待狀態、丟棄遲到的頁面，同時將該裝置標記為忙碌（`busy_devices`），避免在前一次傳輸尚未結束前重複啟動。
6. **送紙器 0 頁與色深靜默調整**：eSCL 送紙器在沒有紙時可能回傳 `S_OK` 但 0 頁，主行程將「送紙器成功結束但未送出任何頁面」對應為 `ScanErrorKind::PaperEmpty`；部分驅動程式在要求灰階或黑白時會靜默改回 24-bit 彩色，worker 皆依實際收到的像素解碼。
7. **最小 Win32 功能集合**：`src-tauri/Cargo.toml` 的 `windows` crate 僅新增 `Win32_Devices_ImageAcquisition`、`Win32_System_Com_StructuredStorage` 與 `Win32_System_Variant` 三項，不變更 `Cargo.lock`，也不新增任何網路 DLL（由 `binary_imports` 測試把關）。

## 沙盒 worker 與隱私

- 掃描工作階段使用專用的 AppContainer `pdf_worker`（與 [create-pdf.md](create-pdf.md) 相同理由：無開啟文件也能掃描，且驅動程式影像不進入既有分頁的 worker）。
- **去中繼資料**：
  - JPEG 經過 `crates/pdf_worker/src/jpeg.rs`（`jpeg::clean`）去除 EXIF、XMP、IPTC、Photoshop 區塊、註解、JFIF 縮圖與尾端多餘資料，不重新編碼並依 EXIF Orientation 設定頁面旋轉。
  - TIFF、BMP 與其他格式由 MuPDF 解為像素再以 `Image::from_pixmap` 重建並以 Flate 壓縮，所有私人標籤（廠牌、機型、時間、作者、驅動程式名稱）均不保留。
  - 產生的單頁與最終 PDF 均移除 `/Info` 與 `/Producer`。
- **頁面尺寸**：依掃描器回報的 DPI（或影像檔頭的 DPI）換算為 PDF 點數（A4 300／600 dpi 皆對應約 595 × 842 pt）。
- **單頁隔離與容錯**：每掃完一頁即由 worker 轉成乾淨的單頁 PDF 並回傳縮圖，主行程隨即釋放原始影像位元組；若其中一頁資料損壞或使 worker 異常結束，已掃好的頁面保留，下一次掃描或建立 PDF 時自動重啟新的 worker。

## 錯誤處理

| 情況 | WIA HRESULT／來源 | 前端顯示與狀態 |
|---|---|---|
| 找不到掃描器 | 枚舉 0 台或 `WIA_S_NO_DEVICE_AVAILABLE` | 顯示說明與重新整理鈕（含 TWAIN 不支援說明） |
| Windows 掃描服務未啟動 | `WIA_ERROR_BUSY` 以外之服務／COM 無法啟動（如 `stisvc` 停用） | 提示檢查「Windows Image Acquisition (WIA)」服務 |
| 送紙器沒有紙 | `WIA_ERROR_PAPER_EMPTY` 或送紙器回 `S_OK` 但 0 頁 | 提示沒有紙；已掃好的頁面保留 |
| 卡紙 | `WIA_ERROR_PAPER_JAM` | 提示卡紙；已掃好的頁面保留 |
| 掃描器離線／拔線 | `WIA_ERROR_OFFLINE`／`WIA_ERROR_DEVICE_COMMUNICATION` | 提示檢查電源或連線；已掃好的頁面保留 |
| 裝置忙碌 | `WIA_ERROR_BUSY` 或前次取消尚未走完（`busy_devices`） | 提示稍候再試 |
| 超過 64 MiB／256 MiB／200 頁 | `STG_E_MEDIUMFULL`／預算／頁數檢查 | 明確說明上限；已掃好的頁面保留 |
| 單頁逾時（300 秒） | 主行程逾時並呼叫 `Cancel` | 提示逾時並釋放介面；已掃好的頁面保留 |
| 驅動影像無法解碼 | worker 回報錯誤 | 提示略過該頁；前面已掃好的頁面保留 |

## 網路掃描器與離線原則

- 負責人 2026-12-14 決定允許使用 WSD 與 eSCL 網路掃描器：資料傳輸由 Windows 內建的 `stisvc` 服務在系統層完成，**PDF Reader 的主行程與 worker 均不開啟任何網路連線**。
- 裝置清單依 WIA 屬性標示連線類型（不另加 SetupAPI）：
  - `WIA_DIP_PNP_ID` 含 `dafwsdprovider` 或 `WIA_DIP_PORT_NAME` 為 `urn:` 標示為「網路」（`network`），並顯示說明文字。
  - eSCL 裝置無法從 WIA 屬性區分 USB 與區域網路，誠實標示為「可能經由區域網路」（`mayBeNetwork`）並顯示說明文字。
- 主行程本身不寫暫存檔，但 Windows WIA 服務或個別掃描器驅動程式可能在系統暫存位置留存暫存資料，屬作業系統與驅動程式行為（已於使用手冊說明）。

## 與 OCR 的關係

- 「從掃描器建立 PDF」產出純影像 PDF 並於新分頁開啟；使用者開啟後即可照既有流程執行掃描頁文字辨識（OCR）與「另存為可搜尋的 PDF」（見 [ocr.md](ocr.md)）。
- 「從掃描器插入頁面」同樣產出純影像掃描頁、**不寫文字層**；插入完成後文件換新 `DocumentId`，既有 OCR 排程器（`src-tauri/src/ocr.rs`）會依 `ocr_auto` 設定（ADR 0015）自動檢查並於記憶體中辨識新插入的掃描頁，與插入其他檔案的掃描頁走同一條路。若要將辨識文字寫進檔案，可再使用「另存為可搜尋的 PDF」。
