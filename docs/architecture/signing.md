# 簽署文件（B3-06）

工作卡 [#237](https://github.com/winner0988/Pdf-reader/issues/237)；[ADR 0020](../adr/0020-document-signing.md)（負責人於 2026-10-21 接受選項 B）；規格 §3「本地數位簽章」的**簽署**部分。驗證見 [signatures.md](signatures.md)，畫面見 [screen-map.md](../ux/screen-map.md)「簽署文件（B3-06）」。

## 範圍

- 用使用者的憑證簽署目前的文件，存成**另一個檔案**（建議檔名 `<原檔名>（已簽署）.pdf`），並在新分頁開啟。目前的文件與它的檔案不會改變。憑證有兩種來源：
  - **這台電腦的憑證**：Windows 憑證存放區（目前使用者的「個人」存放區）裡有私鑰的憑證，包含讀卡機裡的自然人憑證、工商憑證等智慧卡。私鑰留在 Windows 或卡片裡，PIN 由 Windows 或卡片的程式詢問；
  - **憑證檔**：`.pfx`／`.p12`（PKCS #12），有密碼。
- 簽章可以簽在文件裡既有的空白簽章欄位（B9-02、#902），或建立新的簽章顯示在目前這一頁的一個角落（簽署者、日期與原因的方框，可選搭簽名圖片）或不顯示在任何頁面上。原因可以不填。
- **認證簽章（DocMDP，ISO 32000-2 §12.8.2.2，#903）**：文件尚未有任何簽章且 Catalog 沒有 `/Perms /DocMDP` 時，可以勾選「認證文件」並選擇允許的變更等級（`/P 1` 不允許任何變更、`/P 2` 允許填寫表單與簽署〔預設〕、`/P 3` 允許填寫表單、簽署與註解）。看得見、看不見的簽章，以及簽在既有的空白簽章欄位都可以認證。
- 簽章是 `adbe.pkcs7.detached`：CMS、SHA-256，帶簽署時間屬性與憑證鏈。時間是這台電腦的時間，**沒有時間戳記**。
- **完全離線**：不查 OCSP／CRL、不下載中繼憑證。組憑證鏈時要 Windows 只用快取、不自動更新根憑證（`CERT_CHAIN_CACHE_ONLY_URL_RETRIEVAL`、`CERT_CHAIN_DISABLE_AUTH_ROOT_AUTO_UPDATE`）。
- **不做**：
  - 時間戳記（RFC 3161）、內嵌撤銷資訊（DSS／LTV）、PAdES 的基準等級；
  - FieldMDP（`/Lock`）、種子值（`/SV`）或有多個 Widget 的既有空白簽章欄位（對話框會列出並停用、說明原因）；
  - 已加密的文件、還沒儲存的變更。

## 流程

```mermaid
sequenceDiagram
  participant F as 前端（對話框）
  participant M as 主行程
  participant W as 這份文件的 pdf_worker
  participant V as 新的 pdf_worker
  F->>M: check_signing { doc }
  M->>W: ListEmptySignatureFields { doc }（檔案可簽時）
  W-->>M: EmptySignatureFields { fields }（最多 100 個）
  M-->>F: SignCheck（ready { fields, cannotCertify }、encrypted、unsaved、certified）
  F->>M: list_signing_certificates
  M->>M: 讀「個人」存放區（不開金鑰、不碰卡片），比對設定檔指紋
  M-->>F: StoreCertificate[]（號碼、主旨、簽發者、到期日、不能用的原因、lastUsed）
  alt 憑證檔
    F->>M: choose_signing_file
    M->>F: （系統的開啟對話框，只列 .pfx、.p12）
    M->>M: 讀檔（最多 1 MiB），留在記憶體，給它一個號碼
    M-->>F: SigningFile { file, name }
  end
  F->>M: sign_document { doc, key, place, reason, utcOffsetMinutes, certify }
  alt key 是憑證檔 { file, password }
    M->>M: Windows 載入憑證檔（不進存放區、私鑰不可匯出），清除密碼
  else key 是這台電腦的憑證 { certificate }
    M->>M: 在存放區找到這張憑證，向 Windows 或卡片要它的私鑰
  end
  M->>M: 檢查有效期間與用途
  M->>F: （系統的另存對話框，建議「<檔名>（已簽署）.pdf」）
  M->>W: PrepareSignature { doc, file（只能寫入的 handle）, signature }
  W->>W: 另外開啟檔案的位元組，加上簽章欄位與預留的空間，以增量更新寫出
  W-->>M: SignaturePrepared { bytes, contents_start, contents_end }
  M->>M: 檢查預留的空間，簽其他所有位元組（卡片可能在這時要 PIN），寫進空間
  M->>V: Open（副本）、VerifySignatures
  V-->>M: SignatureReport
  M->>M: 新的簽章有效，才取代目的檔；若用這台電腦的憑證，將憑證 DER 的 SHA-256 寫入設定檔
  M-->>F: SignResult { name }（使用者關閉另存對話框則 null）；副本在新分頁開啟
```

1. 對話框一開啟就呼叫 `check_signing`，不能簽的文件在問使用者任何事之前就說明原因（見下方「拒絕的文件」）；可以簽時由這份文件的 worker 列出尚未簽署的空白簽章欄位（最多 100 個，依頁碼與由上而下排序，並標記 `/Lock`、`/SV` 或多個 Widget 等停用原因）。可以簽但不能認證時（`cannotCertify` 為 `alreadySigned`、`alreadyCertified` 或 `tooManyFields`），停用「認證文件」核取方塊並說明原因。
2. 對話框同時呼叫 `list_signing_certificates`，列出這台電腦的憑證；有可以簽署的，就預設用這台電腦的憑證（若上次用的憑證在清單裡且可以簽署，預設選它並標示「上次使用」，否則預設選第一張可以簽署的），否則預設用憑證檔。
3. 選憑證檔時，`choose_signing_file`：主行程顯示開啟對話框，讀進憑證檔的位元組，回給頁面一個號碼與檔名，**沒有路徑**。
4. `sign_document` 的參數是 `SignArgs`（見 [ipc-contract.md](ipc-contract.md)）：文件代號、`key`（憑證檔的號碼與密碼，或這台電腦的憑證的號碼）、位置（既有空白欄位 `{ kind: "field", field, signatureImage? }`、新簽章角落 `{ kind: "corner", pageIndex, corner, signatureImage? }`，或 `null` 表示新的不可見簽章）、原因、這台電腦的時區與 `certify`（`null` 或 DocMDP 等級 `noChanges`／`fillForms`／`fillFormsAndAnnotate`）。若有選簽名圖片，主行程會在問憑證與開啟另存對話框前先確認可解密，已刪除或讀不到時回報 `signatureImageUnavailable`（不寫任何檔案）；接著取得憑證與私鑰，密碼不對或憑證不能用時，也在另存對話框出現**之前**就說，什麼都沒寫。
5. 主行程顯示另存對話框。不能選文件自己的檔案：以訊息方塊說明（`SIGNED_COPY_SAME_FILE_MESSAGE`）後再問一次。
6. 文件自己的 worker 準備副本（`PrepareSignature`），主行程簽署並填入簽章，**另一個新的 worker** 驗證副本，有效才取代目的檔，副本在新分頁開啟。只有以這台電腦的憑證簽署成功（驗證有效且目的檔已取代）以後，主行程才把該憑證 DER 的 SHA-256（64 個小寫十六進位字元）存進 `settings.json` 的 `lastSigningCertificate`；取消、失敗或使用憑證檔簽署都不寫也不改。任何一步失敗都只留下原本的目的檔（如果有的話），暫存檔刪除。

## 誰做什麼

### worker（`crates/pdf_worker/src/engine/signing.rs`）

- 用的是文件開啟時或上次存檔時的**檔案位元組**（`originals`），另外開啟一份：開著的文件與它還沒儲存的編輯都不動。
- 拒絕：
  - 加密的文件（`NotAllowed`；要密碼才能開的是 `Encrypted`）；
  - 認證簽章不允許任何變更（DocMDP `/P 1`）的文件（`NotAllowed`）；
  - 要求建立認證簽章（`certify: Some(..)`），但文件已經有任何已簽的簽章欄位（有 `/V`），或欄位超過 10,000 個、深度超過 64 而沒有全部看過，或 Catalog 已經有 `/Perms /DocMDP`（`NotAllowed`，什麼都不寫）；
  - MuPDF 修復過才開得起來的檔案（`NotAppendable`，回 `Corrupted`）：原本的位元組不能原樣保留，沒有東西可以接在後面。
- 加上一個簽章欄位，或簽進既有的空白簽章欄位（B9-02、#902）：
  - **列出空白欄位**（`ListEmptySignatureFields`、`engine/signatures.rs`）：從 `/AcroForm /Fields` 走訪尚未簽署（沒有 `/V`）且為 `/FT /Sig`、Widget 位於某頁 `/Annots` 上的欄位，最多 100 個，依頁碼與頁面顯示座標由上而下排序。回傳欄位字典物件編號、清理過控制字元的完整名稱（最多 256 bytes）、頁碼、是否可見（非隱藏／不可見／不顯示，且 `/Rect` 的兩邊都至少 8 pt；更小的放不下看得清楚的字），以及不能用的原因（`/Lock`、`/SV`、多個 Widget）。
  - **簽進既有欄位**：worker 準備時**只認物件編號並再檢查一次**該欄位確實仍是可用的空白簽章欄位，否則拒絕且什麼都不寫。只修改該欄位的 `/V` 與 Widget 的 `/AP`（可見時簽章框與欄位一樣大並依頁面旋轉擺正；三行字可以併成兩列或一列，取最小的字最大的排法，所以扁平的欄位也看得清楚；隱藏或太小時不寫 `/AP`，簽成看不見的簽章），把 AcroForm 的 `/SigFlags` 設為 3（認證時另加下面 Catalog 的 `/Perms`）；欄位名稱、`/F` 與其他欄位都不動，不新增 `SignatureN`。
  - **簽章字典**：`/Type /Sig`、`/Filter /Adobe.PPKLite`、`/SubFilter /adbe.pkcs7.detached`、`/Name`（簽署者，UTF-16）、`/M`（簽署時間，帶時區）、`/Reason`（有填才有）、`/ByteRange`，以及 `/Contents`：32 KiB 的十六進位 0（`SIGNATURE_RESERVE_BYTES`）。認證簽章（ISO 32000-2 §12.8.2.2）另加 `/Reference [<< /Type /SigRef /TransformMethod /DocMDP /TransformParams << /Type /TransformParams /P n /V /1.2 >> >>]`（`n` 為 1、2 或 3）。
  - **Catalog 的 `/Perms`**（僅認證簽章）：在 Catalog 加上 `/Perms << /DocMDP <簽章字典的間接參照> >>` 並隨增量更新寫出新版 Catalog（或已存在的間接 `/Perms`）；原本已有 `/Perms`（例如 `/UR3`）時保留其他項目只補上 `/DocMDP`，已有 `/DocMDP` 時拒絕。
  - **新簽章的 Widget**：`/FT /Sig`；名稱是 `SignatureN`，N 是還沒用過的最小數字；`/F 132`（列印、鎖定）。放進頁面的 `/Annots` 與 AcroForm 的 `/Fields`，`/SigFlags` 設為 3。
  - **看得見的簽章**：純文字時在頁面角落畫一個 216 × 54 pt 的方框（若附已存簽名圖片則擴大為 252 × 72 pt，圖片等比例置左、文字在右；若頁面可用寬度 `< 180` pt 則改為圖片在上、文字在下，高度上限 108 pt，均限制在頁面 0.9 倍以內），離邊 36 pt，依頁面的旋轉放在使用者看到的那個角落；字是 9 pt 的內建 Droid Sans Fallback，內容由主行程給（`strings::signature_lines`：「數位簽署：…」「日期：…（UTC+08:00）」「原因：…」）。帶圖時 worker 會先以 `stamp_png_size` 與 `png_is_whole` 檢查 PNG，再經 `Image::from_bytes` → `to_pixmap` → `Image::from_pixmap` 僅保留像素建立 `/I` 圖片 XObject，清除 EXIF/tEXt 等中繼資料。**看不見的簽章**在第一頁，沒有面積且不帶圖片。
- 以**增量更新**寫出：原本的位元組在前，一個都不變。再填入 `/ByteRange` `[0 a b c]`：`/Contents` 的 `<…>` 以外的每一個位元組；回報 `/Contents` 的位置（`contents_start`、`contents_end`）。
- 逾時 5 分鐘（`SAVE_TIMEOUT`），handle 與 `Save` 一樣只能寫入，worker 看不到路徑。

### 主行程（`src-tauri/src/signing.rs`、`documents.rs`）

- 檢查 worker 回報的位置在檔案裡，而且那裡正好是 `<`、偶數個十六進位 0、`>`（`is_room`），才把前後兩段位元組交給 Windows 簽（`CryptMsgOpenToEncode`，`CMSG_DETACHED_FLAG`）。簽章放不進空間時是 `signatureTooLarge`，不寫。
- 若可見簽章有選已存簽名圖片，由主行程在送出 `PrepareSignature` 前一刻才以 `SignatureImages::get_png_zeroizing` 解密進 `Zeroizing<Vec<u8>>`、透過既有加密外 IPC 傳給該文件 worker，不寫任何暫存 PNG、不進設定或 log；`VisibleSignature` 與 IPC 訊框都在丟棄或送出後以 zeroize 抹除明文位元組。若圖片已不存在或無法讀取，回 `signatureImageUnavailable` 並保留原狀。
- 把簽章以大寫十六進位寫進空間（`fill_room`），其他位元組不動。
- 簽署時**不鎖住文件**：worker 準備好副本後就放開文件，再簽署。卡片的 PIN 可能要使用者想一下，這段時間分頁照常使用。
- **另一個新的 worker** 開啟副本，用 B2-14 的驗證檢查它：要有一個簽章是 `Valid` 才算數。`Valid` 只給涵蓋整個檔案的簽章，所以這一個一定是剛加上的。如果是認證簽章，還要確認 `has_doc_mdp` 為真、副本只有這一個簽章且未截斷、而且這個簽章的 `certification` 等於使用者選的 DocMDP 等級（`/P 1`／`2`／`3`）。否則是 `signatureNotValid`，暫存檔刪除。
- 驗證過才取代目的檔：暫存檔在目的檔旁邊，取代的方式同 `Save`（見 [saving.md](saving.md)）。

## 憑證檔與密碼

- 憑證檔由主行程讀，最多 `MAX_CERTIFICATE_FILE_BYTES`（1 MiB）。位元組留在主行程的記憶體裡，直到選了另一個檔或 app 結束；丟掉時清除（`Zeroizing`）。頁面只拿到號碼與檔名，**永遠拿不到路徑與位元組**。只有最後選的那個號碼有效。
- 密碼只在 `sign_document` 送一次，交給 Windows 載入憑證檔後立刻清除（`Password` 在丟掉時清除）。app 不記住憑證檔或密碼；頁面在失敗、完成與關閉對話框時清空密碼欄。
- 載入憑證檔用 `PFXImportCertStore(PKCS12_NO_PERSIST_KEY | PKCS12_ALWAYS_CNG_KSP)`，**沒有** `CRYPT_EXPORTABLE`：
  - 私鑰只在記憶體裡，不寫進使用者的金鑰檔，也不能匯出；
  - 憑證只在記憶體中的存放區，不進 Windows 的「個人」存放區；
  - CI 上的測試確認簽署前後，使用者的金鑰資料夾（`%APPDATA%` 與 `%LOCALAPPDATA%` 底下的 `Microsoft\Crypto`、`Microsoft\SystemCertificates`）沒有任何變化（ADR 0020 POC 第 4 項）。
- 密碼不對，與檔案不是憑證，說的是同一句話（`certificateUnreadable`），不透露是哪一個。
- 拒絕的憑證：
  - 檔案裡沒有私鑰（`certificateNotForSigning`）；
  - 已經過期（`certificateExpired`）、還沒生效（`certificateNotYetValid`）；
  - 金鑰用途有寫、但不含數位簽章或不可否認（`certificateNotForSigning`）。沒有寫用途的憑證可以用。
- 簽署者的名字取自憑證的 CN，沒有的話用 Windows 顯示的名稱；清理控制字元後最多 256 bytes。

## 這台電腦的憑證（Windows 憑證存放區）

- `list_signing_certificates` 只**讀**目前使用者的「個人」存放區（`CertOpenStore`，`CERT_SYSTEM_STORE_CURRENT_USER`，唯讀）：
  - 列出有私鑰的憑證，也就是 Windows 知道私鑰在哪裡的（`CERT_KEY_PROV_INFO_PROP_ID`）：在使用者的金鑰存放區，或在卡片上。卡片插著時，Windows 會把卡片上的憑證放進這個存放區；
  - 不開啟任何金鑰、不碰卡片、不詢問任何事；
  - 每張給：號碼、主旨與簽發者（CN，沒有的話用 Windows 顯示的名稱；清理後最多 256 bytes）、到期日（UTC 的日期）、不能用的原因（`expired`、`notYetValid`、`notForSigning`）、是否為上次使用的憑證（`lastUsed`，只比對 DER 的 SHA-256 指紋，指紋本身不送給頁面），可以簽署的排在前面；最多 `MAX_STORE_CERTIFICATES`（100）張。
- 記住上次用的憑證（B9-04、ADR 0020）：
  - 以這台電腦的憑證簽署**成功**（新的 worker 驗證有效且目的檔已取代）以後，主行程將那張憑證 DER 的 SHA-256 以 64 個小寫十六進位字元寫入 `settings.json` 的 `lastSigningCertificate`（只存指紋，不存主旨、簽發者、到期日或任何其他憑證資料；憑證檔與密碼一律不記，也不覆寫已記住的值）；
  - 設定頁的「簽名」區塊提供「忘記上次用的憑證」（沒有記住時停用），由 `has_last_signing_certificate` 查詢（只回布林值）並以 `forget_signing_certificate` 清除。
- 頁面只拿到號碼。主行程保管最後一次列出的憑證（它們的 DER，是公開的資料）；再列一次時號碼全部換新，舊號碼找不到東西。
- `sign_document` 用這台電腦的憑證時：
  - 在存放區裡找到同一張憑證（`CERT_FIND_EXISTING`），**不匯入、不複製**任何東西；找不到時是 `certificateUnavailable`（例如卡片已拔出）；
  - 檢查有效期間與用途，同憑證檔；
  - 向 Windows 要私鑰（`CryptAcquireCertificatePrivateKey`），**不是**靜默模式，並交給它 app 視窗的 handle：卡片要 PIN 時，由 Windows 或卡片的程式在 app 的視窗上詢問，app 看不到 PIN。優先用 CNG（`CRYPT_ACQUIRE_PREFER_NCRYPT_KEY_FLAG`）：舊式 CSP 的金鑰在可以時也由 CNG 開啟，才能以 SHA-256 簽署；
  - 私鑰拿不到（卡片沒插）時是 `certificateUnavailable`。
- 使用者關閉了詢問 PIN 的視窗：回 `cancelled`，對話框不顯示任何錯誤，可以再試。卡片在簽署途中拔出：`certificateUnavailable`。
- CI 上的測試把測試憑證放進「個人」存放區，私鑰一次由 CNG 金鑰存放區保管、一次由舊式 CSP 保管（ADR 0020 POC 第 3 項），簽完連同私鑰一起移除。智慧卡 CI 測不到，由負責人用自己的卡手動確認。

## 拒絕的文件

| 情況 | 何時說 | 原因 |
|---|---|---|
| 已加密 | 選單停用並標示；對話框開啟時（`encrypted`） | 這一版不簽 |
| 有還沒儲存的變更，包含崩潰復原留下的 | 對話框開啟時（`unsaved`） | 簽的是檔案，檔案沒有這些變更：請先儲存 |
| 認證簽章不允許任何變更（DocMDP `/P 1`） | 對話框開啟時（`certified`） | 加上簽章也是變更 |
| MuPDF 修復過才開得起來 | 簽署時（`corrupted`） | 原本的位元組不能原樣保留 |
| 已經有簽章 | — | **可以簽**：增量更新不動原本的位元組，原本的簽章仍然有效 |

## 錯誤碼

簽署流程會回報下列 8 個 `ErrorCode`，文字見 [screen-map.md](../ux/screen-map.md)「簽署文件（B3-06）」。使用者關閉了詢問 PIN 的視窗時是既有的 `cancelled`，不顯示訊息。

| ErrorCode | 何時 |
|---|---|
| `certificateUnreadable` | 密碼不對，或檔案不是憑證；簽署者的名字是空的 |
| `certificateExpired`／`certificateNotYetValid` | 憑證的有效期間不含現在 |
| `certificateNotForSigning` | 沒有私鑰，或金鑰用途不含簽章 |
| `signatureTooLarge` | 簽章比預留的 32 KiB 大（憑證鏈很長時） |
| `signatureNotValid` | 簽好的副本沒有通過新 worker 的驗證（或認證簽章的 `/Perms /DocMDP` 與 `/P` 等級不符使用者選的值） |
| `certificateUnavailable` | 這台電腦的憑證已不在存放區，或私鑰拿不到（卡片拔出、沒有讀卡機） |
| `signatureImageUnavailable` | 所選的已存簽名圖片已被刪除或無法讀取（#744） |

## 測試

- **worker**（`engine/signing.rs` 的單元測試）：
  - 版面與 `/ByteRange`：涵蓋 `/Contents` 以外的每一個位元組，原本的位元組在前、不變；
  - 看不見的簽章什麼都不畫；看得見的方框在四個角，包含旋轉的頁面；
  - 帶簽名圖片的可見簽章（#744）：四個角與旋轉頁面上圖片保持正立在左、文字在右；窄頁自動改為圖片在上、文字在下；EXIF／`tEXt`／`/Metadata` 與路徑資訊完全不寫入簽署副本；非 PNG、過大或截斷的圖片在寫出 0 位元組前拒絕；
  - 第二個簽章叫 `Signature2`；
  - 認證簽章（#903）：`/P 1`、`/P 2`、`/P 3`（可見與不可見）寫出正確的 `/Reference` 與 `/Perms /DocMDP`；保留既有的直接與間接 `/Perms` 其他項目（含 `benign/perms-ur3.pdf` 的 `/UR3`）；已有簽章、欄位沒有全部看過，或已有 `/Perms /DocMDP` 時拒絕且寫出 0 位元組（指到不存在的物件或 `null` 的 `/DocMDP` 不算）；`/P 2` 副本可再加一般簽章，`/P 1` 照舊拒絕；簽在既有空白欄位時三個等級的 `/Perms /DocMDP` 都指到那個欄位的簽章字典、欄位名稱與數量不變，認證後（`/P 2`、`/P 3`）另一個空白欄位還能簽一般簽章但不能再認證；
  - 加密、DocMDP `/P 1`、修復過的檔案被拒絕，而且沒有寫出任何東西；
  - 日期的時區寫法。
- **主行程**（`signing.rs`、`settings.rs`、`documents.rs`）：
  - 時區換算、填入與檢查空間、只認最後選的憑證檔與最後列出的號碼；
  - 到期日的寫法；PIN 沒給（`cancelled`）、卡片拔出（`certificateUnavailable`）與其他失敗分得開；
  - 指紋格式與讀寫（不合格的指紋當成沒有、只存指紋）、成功才記（取消、失敗、憑證檔簽署不記也不改）、忘記以後清單沒有標記；
  - 已存簽名圖片解密傳遞與刪除後事前拒絕（`signatureImageUnavailable`），以及不寫入路徑或 EXIF 到副本；
  - `verified_copy` 檢查認證簽章的 `has_doc_mdp`、唯一 `Valid` 簽章與 `/P` 等級（不符、缺漏、或非整個檔案時拒絕）；
  - 準備好的副本只在空間裡被簽，其他位元組不動；
  - 不能簽或不能認證（已有簽章、`alreadyCertified`）的文件在問使用者任何事之前就說（含 `benign/perms-ur3.pdf` 可認證）。
- **只在 CI 上做**：這些測試要讓 Windows 載入測試憑證，`PDF_READER_TEST_SIGNING=1` 才在本機做。
  - 簽兩段位元組，以 `CryptVerifyDetachedMessageSignature` 驗證；改一個位元組就不成立；
  - 使用者的金鑰資料夾沒有變化；
  - 密碼不對與不是憑證都是 `Unreadable`；過期的與只能加密的憑證被拒絕；
  - 簽好的副本（含純文字、帶簽名圖片與三個 DocMDP 等級認證）通過新 worker 的驗證，改一個位元組就不成立，且不留下任何暫存圖片檔；`/P 2` 認證副本再加一般簽章兩個皆有效且認證仍在，`/P 1` 拒絕再簽，既有 `/Perms /UR3` 認證後保留；簽在既有空白欄位（可見、隱藏、兩頁各一個）的認證副本也驗證；
  - 放進「個人」存放區的測試憑證（CNG 與舊式 CSP 的私鑰各一次）：列得出來、可以簽、簽章成立；過期的與只能加密的列出來並說明原因、被拒絕；移除後是 `Unavailable`；使用者的金鑰資料夾在全部移除後與開始前一樣。
- **契約**（`validate.rs`、`worker.rs`）：`SignArgs` 的密碼、原因、時區、`certify`（只接受 `null` 或三個 DocMDP 等級）與 `place.signatureImage`（不允許帶於 `place: null`）；這台電腦的憑證只用號碼，帶密碼、PIN 或其他欄位都被拒絕；`SignaturePrepared` 的空間大小與位置；`NewSignature` 的 `certify` 與 `VisibleSignature` 帶圖往返與 `Debug` 遮罩圖片位元組。
- **畫面**（`src/features/signing/Signing.test.tsx`、`src/features/settings/SignaturesSection.test.tsx`）：
  - 送出的參數、原因的長度、錯誤的說明（含 `signatureImageUnavailable`）；
  - 選單與各種拒絕、簽署成功、換角落、看不見的簽章；
  - 認證文件選項（#903）：預設不勾、勾選後預設 `/P 2` 並顯示三個等級與各自說明、可見與不可見皆可認證、重開重置、已有簽章或已認證時停用核取方塊並說明原因；
  - 簽名圖片與文字選項：列出與預覽已存簽名、無圖片時開啟建立對話框並自動選取、選「不顯示在頁面上」時停用圖片選項與不送出圖片、鍵盤操作與焦點保留；
  - 失敗時清空密碼、關閉另存對話框後可以再試、每次開啟都重新開始；
  - 這台電腦的憑證：預設選上次用的（`lastUsed`）並標示「上次使用」、上次用的不能用或不在時照第一張可用憑證的預設、不要密碼、只送號碼；不能用的憑證停用並說明原因；沒有可以簽署的憑證時改用憑證檔；重新整理；PIN 沒給時不說話，卡片拔出時說明；讀取失敗時可以再試；設定頁的「忘記上次用的憑證」按鈕；
  - `AccessibilityComponents.test.tsx` 的 axe 檢查（含展開簽名圖片選項、勾選認證與停用認證原因，以及標示「上次使用」的 `SignDialog`）。
- **真的 app**（`tests/e2e/signing.spec.ts`）：
  - 有未儲存變更的文件說明原因、已加密的文件停用選單；
  - **只在 CI 上做**：以 PowerShell 把 `signer.pfx` 放進「個人」存放區，在對話框選這張憑證、不用密碼簽署，副本在新分頁開啟、簽章有效；接著再開簽署對話框確認預設選同一張並標示「上次使用」，再到設定頁忘記後確認不再標示；結束時連同私鑰移除；
  - **只在 CI 上做**（`E2E_SIGNING=1` 才在本機做）：用 `tests/corpus/certificates/signer.pfx` 簽署（含純文字、帶簽名圖片與勾選「認證文件」），副本在新分頁開啟、簽章有效但無法確認簽署者（認證副本另於簽章資料顯示「認證簽章」與允許的變更，且重開簽署對話框時「認證文件」停用並顯示原因；認證也簽在兩頁各一個空白欄位的文件，認證後對話框仍列出另一個欄位），原檔的雜湊不變、副本以原檔的位元組開頭，檔案與頁面裡都沒有密碼；密碼不對與過期的憑證各說一句，沒有寫出檔案。
- **手動，由負責人做**：
  - 以 Adobe Acrobat Reader 開啟簽好的副本（含純文字與帶簽名圖片），確認簽章有效、看到圖片與文字且只是不信任簽署者（ADR 0020 POC 第 2 項）；
  - **認證簽章（DocMDP，#903）**：以 Adobe Acrobat Reader 開啟以 `/P 1`、`/P 2`、`/P 3` 認證的副本，確認顯示「已認證」與對應的允許變更（不允許任何變更／允許填寫表單與簽署／允許填寫表單、簽署與註解）；再對 `/P 2` 的副本加一個看得見的新簽章（新的欄位），確認認證仍然成立、兩個簽章都有效；
  - **既有空白簽章欄位**（#902）：簽署 `tests/corpus/benign/signature-field-unsigned.pdf`（簽在 `ApplicantSig`），以 Adobe Acrobat Reader 開啟簽好的副本，確認 `ApplicantSig` 欄位顯示已簽署、外觀擺正於欄位框內，且沒有多出 `Signature1`；再簽一次並勾選「認證文件」，確認顯示「已認證」；
  - **智慧卡**：插入自然人憑證（或其他卡片），在對話框的「這台電腦的憑證」選它，PIN 由卡片的程式詢問，簽好的副本簽章有效；拔出卡片後再簽，說明找不到憑證或私鑰；在 PIN 視窗按取消，對話框不顯示錯誤。

測試用的憑證在 `tests/corpus/certificates/`，見 [tests/corpus/README.md](../../tests/corpus/README.md)「測試用的簽章金鑰」。
