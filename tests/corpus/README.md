# 測試 PDF 語料庫

所有檔案都由 [`generate.py`](generate.py)（只用 Python 標準函式庫）產生。**不要手動修改或新增 PDF**；要新增樣本就修改產生器。

```bash
python tests/corpus/generate.py           # 重新產生已提交的檔案與 manifest.json
python tests/corpus/generate.py --large   # 另外產生大型檔案到 large/output/（不提交）
```

輸出是位元組層級可重現的：不壓縮、不用亂數、沒有時間戳，在任何平台與 Python 3.9+ 結果都相同。CI 的 `Guardrails` 會重新產生並比對，不一致就失敗。

## 安全規則

- **惡意樣本只「宣告」危險動作，不含任何 exploit 或 shellcode。** 目標一律是 `.invalid` 網域（RFC 2606，永遠無法解析）或不存在的程式名稱，例如 `https://beacon.example.invalid/`、`\\share.example.invalid\x`、`does-not-exist.example.exe`。
- 不從網路下載任何樣本，不使用任何真實文件或個人資料。
- 即使如此，也**不要**用其他 PDF 閱讀器開啟 `malicious/` 中的檔案做實驗；請用本專案的應用程式或測試。

## 分類

| 目錄 | 內容 | 用途 |
|---|---|---|
| `benign/` | 一般文件：單頁、多頁、中英文、三層目錄、內部連結、外部連結、旋轉頁、不同尺寸、純圖片、掃描頁（`scanned-text.pdf`：一張兩行文字的圖片，沒有文字層，OCR 的樣本；`scanned-two-columns.pdf`：一張圖片中有一個標題與左右兩欄各兩段、每段 4 行的方塊字，沒有文字層，Markdown 匯出依區塊與段落分段的樣本，ADR 0040 POC 第 5 項，#855）、安全遮蔽樣本（`redaction-sample.pdf`：文字、便條、欄位、連結、書籤、資訊；B2-22；`personal-data.pdf`：合成個資樣式，含正確與錯誤檢查碼、跨行；B3-14 #302；`alt-text-shared-form.pdf`、`alt-text-nested-forms.pdf`、`alt-text-mixed.pdf`：共用表單、巢狀表單與混用內嵌／具名／結構元素替代文字的有標籤樣本，ADR 0038 #803）、相片（`photo-exif.pdf`：JPEG 原樣放進 PDF，帶著 EXIF、XMP、IPTC、註解、縮圖與結尾之後的第二張圖，B3-04 清除 EXIF 的樣本）、JPEG 2000（`jpx-image.pdf`：`/Filter /JPXDecode` 灰階小圖，#554）、文字擷取（`text-render-modes.pdf`：文字繪製模式 0、4～7 各一個字，一個文字物件從模式 4 換到 7 再換到 5，同一個字畫兩次，#628；`text-clip-mode-switch.pdf`：一個文字物件先用模式 7 裁切 Hello、再用模式 0 畫 World，`ET` 之後在同一個 `q`…`Q` 裡填滿藍色，#638；`text-clip-ligature.pdf`：ToUnicode 對到 f、i 兩個字的 fi 連字，模式 0、4、7 各一個，#678；`type3-decimal-glyph-names.pdf`：Type3 字型以 `/g32` 這類十進位字元碼命名字形；`truetype-glyph-index-names.pdf`：沒有嵌入的 TrueType 字型以 `/g0024` 這類十六進位字形編號命名字形，#629）、圖層（`layers-hidden.pdf`：以 `/D /OFF` 關掉的純紅方塊圖層；`layers-visible.pdf`：預設顯示的純藍方塊圖層；`layers-base-off.pdf`：`/BaseState /OFF` 隱藏圖層；`layers-intent-design.pdf`：`/Intent /Design` 隱藏圖層；`layers-ocmd-ve.pdf`：OCMD `/VE` 隱藏內容；`layers-empty-ocgs.pdf`：`/OCGs` 為空陣列，#703）、加密（RC4 40-bit、AES-256）；已簽章、DocMDP 認證簽章、空白簽章欄位（`signature-field-unsigned.pdf`、`signature-fields-two-pages.pdf`、`signature-field-hidden.pdf`、`signature-field-locked.pdf`、`signature-field-seed-value.pdf`、`signature-fields-one-signed-one-unsigned.pdf`，#902）；表單計算（`form-calculation.pdf`：兩個有按鍵與格式腳本的數字欄位與總計；`form-calculation-total-only.pdf`：只有總計有腳本，ADR 0021 #238）；匯出 Word 版面樣本（`docx-paragraphs.pdf`：左／中／右／左右對齊、縮排、間距與分隔線；`docx-bordered-table.pdf`：有框線表格，含表頭底色、多行儲存格、水平跨欄合併與垂直合併；`docx-borderless-table.pdf`：無框線對齊表格，ADR 0041 #877；`docx-two-column.pdf`：跨欄標題、摘要、雙欄內文與結語；`docx-header-footer.pdf`：三頁重複頁首頁尾與 `Page N of 3` 頁碼；`docx-header-footer-zh.pdf`：五頁中文重複頁首與「第 N 頁，共 5 頁」頁尾；`docx-mixed-orientation.pdf`：A4／Letter 直向含頁首頁尾、A3 橫向與旋轉橫向不含頁首頁尾；`docx-varying-header-numbers.pdf`：每頁不同發票號、日期與章節號的反例；`docx-distinct-headers.pdf`：每頁不同頁首頁尾的反例，ADR 0041 #878；`docx-list.pdf`：項目符號清單（兩項會換行）與編號清單；`docx-not-a-list.pdf`：年份、小數、內文裡的「1.」、單獨的破折號與不連續編號的反例；`docx-picture-beside-text.pdf`：左邊一張圖、右邊一段文字、下面一段全寬文字；`docx-vertical-zh.pdf`：橫排標題與兩行由右到左的直書，ADR 0041 #879；`docx-vertical-pages-zh.pdf`：四頁有頁碼的直書：兩頁的信、上下兩排、圖片旁邊，#949）、偵測表單欄位樣本（`form-detection.pdf`：沒有欄位的印刷表單、旋轉的頁面、已有欄位的頁面、只有內文與裝飾線的頁面，#929；`perms-ur3.pdf`：Catalog 已有 `/Perms /UR3`、沒有 `/DocMDP`，可以認證且要保留 `/UR3`，#903） | 功能測試（MVP-06～12）；ADR 0006、ADR 0010、ADR 0016、ADR 0041 的測試 |
| `malicious/` | 主動內容與遠端引用：JavaScript、OpenAction、AA、Launch、SubmitForm、ImportData、GoToR（UNC）、GoToE、遠端檔案規格、XFA、嵌入檔案、不會結束的計算腳本（`form-script-runaway.pdf`，#238）；危險 scheme 與偽裝連結 | 封鎖與偵測（MVP-11、MVP-12） |
| `malformed/` | 截斷、xref 錯誤、頁面樹循環、目錄循環、超大頁面、深層巢狀、零頁、非 PDF、空檔、JPEG 2000 碼流 tile-part 多於 TLM 標記（`jpx-tile-parts-beyond-tlm.pdf`，#539 回歸樣本）、畫不完的 tiling pattern（`tiling-pattern-large-tile.pdf`：和頁面一樣大的格子每 0.1 點重複一次；`tiling-pattern-blend.pdf`：資源裡有混合模式、每 0.001 點重複一次的 1 點格子；#550）、線條遠多於偵測表單欄位上限的格線頁（`form-detection-grid.pdf`，#929）、結構樹的項目沒有上層連結（`structure-elements-without-parent.pdf`，#963）、開啟之後才會被修復的檔案（`late-repair.pdf`：只有第 2 頁內容的 xref 位移是錯的；`late-repair-loses-page.pdf`、`late-repair-loses-field.pdf`：檔案裡還留著舊的頁面樹或舊的目錄，修復後會少一頁或少掉欄位，#958） | 錯誤處理、fuzzing 種子（QA-03） |
| `images/` | 自訂印章用的圖片（B2-08）：帶 EXIF（GPS、相機型號、時間）的 JPEG、帶文字與 `eXIf` 區塊且角落透明的 PNG、標頭謊稱 60000 × 60000 的 PNG。不是 PDF，列在 `manifest.json` 的 `images`，不在 `files` | 圖片解碼與中繼資料的清除 |
| `sources/` | 「從檔案建立 PDF」的來源檔（B3-03）：純文字、網頁（連到 `.invalid` 主機與本機檔案、含指令碼）、SVG、EPUB、XPS、Word、Excel、PowerPoint，以及一個謊稱解開後有 3.5 GiB 的 Word 檔。不是 PDF，列在 `manifest.json` 的 `sources`，不在 `files`。ZIP 類的檔案不壓縮、日期固定為 1980-01-01，所以位元組可重現 | 轉換、不連網不執行、不帶出來源的中繼資料、記憶體上限（B3-03）；fuzzing 種子 |
| `form-data/` | 匯入表單資料的檔案（B9-05、ADR 0042）：四種格式各有可以匯入的（給 `benign/form-data-export.pdf` 的欄位），與每一條拒絕規則各一個：FDF 的串流、加密、成環或找不到的參照、層數過多；XML 的 DOCTYPE、外部與未宣告的實體、UTF-16、沒有關閉的元素；CSV 的多列、欄數不一致、名稱重複、Big5、位置不對的引號。不是 PDF，列在 `manifest.json` 的 `formData`，不在 `files`；`refused` 是拒絕的原因，可以匯入的是 `null` | 匯入表單資料的讀取器；fuzzing 種子（`form_data_*`） |
| `certificates/` | 簽署用的憑證檔（B3-06）：同一把測試金鑰與三張憑證，各一個 `.pfx`：可以簽署的（`signer.pfx`）、只在 2020 年有效的（`expired.pfx`）、金鑰用途只有金鑰加密的（`encryption-only.pfx`）。密碼都是 `corpus-test-password`。不是 PDF，列在 `manifest.json` 的 `certificates`，不在 `files` | 簽署與拒絕不能用的憑證（B3-06）；載入憑證檔的測試只在 CI 上做 |
| `large/output/` | 1000 頁約 200 MB、10 萬個目錄項目（`--large` 產生，不提交） | 效能與上限（MVP-07、09、10） |

每個檔案的用途、預期頁數、預期的安全發現、可搜尋文字與預期行為都列在 [`manifest.json`](manifest.json)：

| 欄位 | 說明 |
|---|---|
| `path` | 相對於本目錄 |
| `category` | `benign`／`malicious`／`malformed`／`large`（`images`、`sources`、`form-data` 與 `certificates` 的項目在各自的清單裡，沒有 `pages`、`findings`、`text`） |
| `purpose` | 這個樣本測什麼 |
| `expected` | 應用程式應有的行為 |
| `pages` | 預期頁數；損毀檔為 `null`（依修復結果而定） |
| `findings` | 預期的安全發現，名稱與 `ipc_contract` 的 `FindingKind` 相同（camelCase） |
| `text` | 預期可搜尋到的文字 |
| `bytes`、`sha256` | 已提交檔案的大小與雜湊 |
| `onDemand` | `true` 表示由 `--large` 產生、不在 repo 中 |

## 已驗證

- 所有 benign／malicious 樣本的 xref 位移都指向正確的物件（產生器內建檢查）。
- 以 Chromium 內建的 PDF 檢視器（PDFium，與 MuPDF 無關的另一套引擎）開啟：目錄、中英文字、圖片、不同頁面尺寸、1000 頁大型檔都能正常顯示；加密檔會要求密碼。
- 加密實作（RC4 40-bit，標準安全處理常式 R2）：以相同程式碼產生空白使用者密碼的版本，PDFium 能直接解密並顯示正確文字。
- **AES-256（R6）**：
  - 產生器自己的 AES 每次執行都先以 FIPS-197 的測試向量自我檢查（`check_aes`）；
  - `crates/pdf_worker/tests/corpus_crypto.rs` 以 MuPDF 確認兩個加密樣本都需要密碼、拒絕錯誤的密碼，並能以使用者密碼與擁有者密碼解密出正確文字；worker 本身則回報「加密，不支援」。
- **簽章**：
  - 兩個簽章樣本以 OpenSSL（`openssl cms -verify -noverify`）驗證成功，驗證的內容正好是 `/ByteRange` 涵蓋的位元組；
  - 改動其中一個位元組後驗證失敗；
  - 同一個 Rust 測試確認 MuPDF 讀得到簽章欄位、`/ByteRange` 涵蓋 `/Contents` 以外的整個檔案，以及 DocMDP 的 `P 1`。

## 測試用的簽章金鑰

- `signed.pdf` 與 `signed-docmdp-p1.pdf` 以 RSA-2048 的測試金鑰簽章（SHA-256，`adbe.pkcs7.detached`），憑證是自簽的：
  - 主體為 `CN=PDF Reader test corpus signer (NOT TRUSTED)`；
  - 有效期間 2026-01-01～2036-01-01。
- 金鑰在每次產生時由 `generate.py` 以固定的種子推導。
- `certificates/` 的三個 `.pfx` 是**同一把金鑰**配上三張不同的自簽憑證（B3-06）：
  - `signer.pfx` 的憑證就是上面那一張（用途：數位簽章、不可否認）；
  - `expired.pfx` 只在 2020 年有效，`encryption-only.pfx` 的金鑰用途只有金鑰加密，都是給「拒絕」的測試用；
  - 金鑰以測試密碼 `corpus-test-password` 加密（PBES2：PBKDF2-HMAC-SHA256、AES-256-CBC；完整性以 HMAC-SHA256），鹽與 IV 也由固定的種子推導，所以位元組可重現。
- 所以 repo 裡有這把金鑰，但它和密碼都是公開的測試資料，**沒有其他任何金鑰**。Windows 讀得懂這三個檔案，由 CI 上的簽署測試確認（見 [signing.md](../../docs/architecture/signing.md)）。
- 任何人都能以同樣方式重建它，所以它只能用於這個語料庫：**不得信任這張憑證，也不得把這把金鑰用在任何其他地方。**

## 注意

- `mixed-text-zh-en.pdf` 的中文字型沒有嵌入。worker 以內建的 Droid CJK 字型顯示它（DEC-03）；沒有 CJK 備援字型的引擎無法載入這個字型，中文既畫不出來也搜尋不到。
