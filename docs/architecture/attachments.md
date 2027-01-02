# 附件架構（Attachments Architecture）

> 本文件說明 PDF Reader 的附件（內嵌檔案）清單與另存機制（需求 B3-20，依循 [ADR 0025](../adr/0025-attachments-save-only.md) 選項 B 及 AGENTS.md 原則 3「主動內容預設封鎖」），以及新增與刪除附件（B14-01，[第 7 節](#7-新增與刪除附件b14-01)）。

---

## 1. 核心原則

1. **永遠不由 App 開啟附件**：App 內不提供任何「開啟附件」的按鈕或快捷鍵，亦不調用系統預設程式直接執行不可信的檔案。
2. **只列出與另存**：使用者可檢視文件中的附件清單，並透過系統另存對話框存入本機磁碟。新增與刪除附件是編輯（ADR 0013），見第 7 節；附件的內容仍然從不開啟。
3. **標記為來自網際網路（Mark of the Web）**：另存至 NTFS 磁區時，主行程會於檔案寫入 `Zone.Identifier` 替代資料流（`[ZoneTransfer]\r\nZoneId=3\r\n`），使 Windows SmartScreen 與 Office 受保護的檢視等系統防禦機制能於使用者未來執行時進行安全檢查。
4. **取出的內容不進 IPC 與前端**：附件解碼後的檔案內容直接由 worker 寫入主行程交出的作業系統檔案控制代碼（write-only handle），不經過 IPC 訊息，亦不載入前端記憶體。

---

## 2. 模組架構與職責劃分

```mermaid
sequenceDiagram
    autonumber
    actor User as 使用者
    participant UI as 前端介面（側欄附件分頁）
    participant Main as Tauri 主行程
    participant Host as worker_host
    participant Worker as 沙盒 worker

    Note over User,UI: 1. 檢視附件清單
    UI->>Main: get_attachments(doc)
    Main->>Host: WorkerRequest::GetAttachments
    Host->>Worker: GetAttachments
    Worker-->>Host: WorkerResponse::Attachments (上限 1,000 項)
    Host-->>Main: attachments
    Note over Main: 二次名稱清理、副檔名解析、AssocIsDangerous 判定
    Main-->>UI: Vec<AttachmentInfo> (包含 isDangerous, extension, annotations, staysInFile)
    UI-->>User: 顯示清單（真實副檔名標籤、危險警告圖示）

    Note over User,UI: 2. 另存附件
    User->>UI: 點擊「另存…」
    opt 為危險檔案類型 (isDangerous)
        UI-->>User: 彈出確認對話框（警告可執行風險）
        User->>UI: 確認繼續另存
    end
    UI->>Main: save_attachment(doc, attachment_id)
    Note over Main: 重新向 worker 取清單，確認這個 id 在清單上
    Note over Main: 呼叫 IFileSaveDialog（建議清理後之檔名，先列出附件自己的類型）
    User->>Main: 選擇儲存路徑
    Note over Main: 拒絕存回文件本身；於目標資料夾建立臨時檔
    Main->>Host: write_attachment(doc, id, tmp_file)
    Host->>Worker: 傳遞只寫 handle
    Worker-->>Host: 只寫清單上的附件，解碼並寫入 (上限 512 MiB)，回傳寫入位元組數
    Host-->>Main: WorkerResponse::AttachmentWritten
    Note over Main: 驗證檔案大小、原子換名 (ReplaceFileW)
    Note over Main: 寫入 Zone.Identifier 流 (ZoneId=3)
    opt 若檔案系統不支援資料流 (如 FAT32)
        Note over Main: 保留檔案，回傳 marked: false
    end
    Main-->>UI: SaveAttachmentResult { bytes, marked }
    opt 若 marked 為 false
        UI-->>User: 提示「這個檔案沒有『來自網際網路』的標記」
    end
```

---

## 3. 檔名清理規則（Sanitization）

PDF 中的檔名由不受信任的文件提供，可能夾帶路徑穿越、控制字元、RLO（雙向文字反轉）欺騙、非法字元或 Windows 保留裝置名稱。規則只寫一次（`ipc_contract::attachments::clean_attachment_name`），worker 列清單時清理一次，主行程收到清單後再清理一次（雙重防護）：

1. **路徑分離**：以 Unix（`/`）與 Windows（`\`）路徑符號切開，僅保留最後一段非空的檔名。
2. **字元過濾**：移除控制字元、隱形格式字元（雙向文字控制 U+202A–U+202E、U+2066–U+2069、U+200E、U+200F，零寬字元等，與 `ipc_contract::text` 共用同一份判定）及 Windows 檔名禁用字元（`< > : " / \ | ? *`）。冒號被移除，所以檔名不能指定替代資料流。
3. **空白與結尾點清理**：移除結尾之空白字元與半形句點（`.`），防止 Windows 檔名正規化漏洞。
4. **空檔名替換**：若清理後為空，以「附件 n」（從 1 起算）命名。
5. **保留裝置名稱防護**：若第一個點之前的部分是 Windows 裝置名稱（`CON`、`PRN`、`AUX`、`NUL`、`CONIN$`、`CONOUT$`、`COM0`–`COM9`、`LPT0`–`LPT9`，以及 `COM¹`–`COM³`、`LPT¹`–`LPT³`；不分大小寫，後面的空白也忽略），於開頭加入底線（如 `_CON.txt`）。
6. **長度上限**：截斷至 `MAX_ATTACHMENT_NAME_BYTES`（255 位元組），切在字元邊界；16 位元組以內的副檔名保留，讓長檔名仍看得出類型。

清單上的大小（`/Params /Size`）是文件自己宣稱的，只用來顯示；另存時以實際解碼的位元組數為準。

---

## 4. 危險類型判定（Dangerous File Types）

依據 ADR 0025，危險類型以系統 API 結合內建固定清單雙重把關：
1. **無副檔名**：沒有副檔名的檔案直接視為危險類型。
2. **固定清單**：
   - 含巨集之 Office 格式：`.docm`、`.dotm`、`.xlsm`、`.xltm`、`.xlam`、`.pptm`、`.potm`、`.ppam`、`.ppsm`、`.sldm`。
   - 磁碟映像檔：`.iso`、`.img`、`.vhd`、`.vhdx`。
   - 捷徑：`.lnk`、`.url`、`.settingcontent-ms`、`.library-ms`、`.search-ms`。
   - 腳本：`.hta`、`.js`、`.jse`、`.vb`、`.vbs`、`.vbe`、`.wsf`、`.wsh`、`.ws`、`.wsc`、`.ps1`、`.ps1xml`、`.ps2`、`.ps2xml`、`.psc1`、`.psc2`、`.bat`、`.cmd`、`.reg`、`.chm`。
   - 可執行檔、安裝檔與套件：`.exe`、`.com`、`.scr`、`.pif`、`.cpl`、`.msi`、`.msp`、`.jar`、`.gadget`、`.application`、`.appref-ms`、`.appx`、`.appxbundle`、`.msix`、`.msixbundle`、`.appinstaller`、`.diagcab`；Office 增益集 `.xll` 也列在上面的 Office 類。
3. **Windows `AssocIsDangerous`**：清單外的類型再問 Windows 自己的清單（含系統管理員的原則）。

清單在 `src-tauri/src/attachments.rs`，副檔名不分大小寫。

危險類型於介面標示醒目的警告圖示，另存前彈出確認對話框：「這是可以執行的檔案類型（{ext}）。它來自 PDF，可能有害。只在你信任寄件者時才開啟它。」

---

## 5. 介面選擇理由：側欄分頁 vs 對話框

在實作介面時，選擇將附件清單放置於**側欄分頁（Sidebar Tab）**而非獨立對話框（Dialog），其評估理由如下：

1. **閱讀與對照的工作流**：合約、技術手冊或作品集（portfolio）通常在內文中提及附件。側欄分頁允許使用者在滾動檢視與閱讀文件的同時瀏覽附件清單，不會遮蔽閱讀視野。
2. **一致的導覽模型**：既有側欄已包含「目錄（Outline）」、「縮圖（Thumbnails）」與「編輯（Redactions）」三個主要導覽分頁，將「附件」作為第四個導覽維度，使用者能以統一的心智模型切換。
3. **避免強制阻斷**：對話框為強制焦點模式（modal），開啟時無法操作文件縮放或頁面跳轉；側欄則保持非阻斷（non-modal），使用者可在確認或另存時自主決定時機。

---

## 6. 資安與日誌保護

1. **機敏文件警示**：若文件帶有機敏標記（`is_sensitive`），另存時明確提示使用者：「存下來的檔案不在機敏保護內。」
2. **日誌與隱私**：日誌僅記錄附件數量與操作結果，**絕不**記錄附件名稱或路徑。
3. **無最近開啟紀錄**：另存對話框設 `FOS_DONTADDTORECENT`，附件不列入 Windows 最近項目，亦不進 App 的最近開啟檔案清單。
4. **只能取出清單上的附件**：附件以其內嵌檔案串流的物件編號識別。Worker 寫檔前重新找一次附件，id 不在清單上就拒絕（`InvalidRequest`），所以 id 不能拿來讀文件裡的其他物件；同一個串流在名稱樹與頁面註解都出現時只列一次。名稱樹最多走 32 層、遇到走過的節點就停，清單最多 1,000 項。
5. **解壓縮炸彈防護**：MuPDF 會先把整個串流解碼到記憶體。它自己會擋下壓縮炸彈（`fz_read_best`：超過串流長度約 600 倍且至少 100 MiB 就停），其餘由 worker 的記憶體上限擋下；解碼後超過 512 MiB（`MAX_DOCUMENT_BYTES`）的附件也拒絕。這不是事先檢查：失敗時 worker 回傳錯誤、什麼都沒寫，主行程刪除臨時檔，worker 繼續服務。

---

## 7. 新增與刪除附件（B14-01）

兩者都是一次編輯（ADR 0013）：改 worker 記憶體中的文件，可以復原與重做，存檔時才寫進檔案。需要作者允許修改內容（`modify`）。

### 新增

1. 前端呼叫 `pick_attachment_file(doc)`。主行程先檢查權限，再顯示開啟對話框（一個檔案，不限類型，不進最近項目）。
2. 主行程讀取檔案：必須是一般檔案，最大 64 MiB（`MAX_SOURCE_BYTES`）；讀取時不鎖文件。檔名經 `clean_attachment_name` 清理。
3. 內容由主行程保管（`src-tauri/src/sources.rs`），和「插入其他檔案的頁面」共用上限：16 個、合計 128 MiB（[merge.md](merge.md)）。前端只拿到代號與清理過的名稱，拿不到路徑與內容。
4. 前端送 `Edit::AddAttachment { file }`；主行程把名稱與內容放進 `WorkerEdit::AddAttachment` 交給文件的 worker。

代號是 `AttachmentFileId`，不是 `SourceId`：沒有檢查過的檔案內容不能被當成「乾淨的 PDF 副本」拿去插入頁面。

寫進文件的只有內容、檔名與大小（`/F`、`/UF`、`/EF`、`/Params /Size`）。不寫路徑、日期、作者、說明與檢查碼。`/F` 是給舊程式看的，非 ASCII 字元換成 `_`。同名的檔案並存，名稱樹的鍵加上「 (2)」。內容不壓縮。附件滿 1,000 個（`MAX_ATTACHMENTS`）時拒絕。

### 刪除

`Edit::DeleteAttachment { attachment }` 移除這個內嵌檔案串流的所有入口：

- 名稱樹裡指向它的每一個名稱。樹空了就拿掉 `/EmbeddedFiles`。
- 每一頁上含有它的附件註解，連同回覆與彈出視窗。這時另外需要作者允許註解（`annotate`），由 worker 檢查，不允許就整次拒絕。
- 文件其他地方描述同一個檔案的檔案規格，例如 `/AF` 或多媒體註解的資源：整個拿掉，連同名稱樹裡排在它前面的名稱。相關檔案（`/RF`）裡的這個檔案與名稱也一樣。在其他陣列裡，它的位置換成 `null`，旁邊的內容不動。
- 以名稱提到它的地方：作品集一開始顯示的檔案（`/Collection /D`），以及指向這份文件的附件內部的連結（`/GoToE` 的 `/T /N`）。另一個附件用同樣的名稱時不動；從別的檔案（`/F`）或上一層文件開始找的連結也不動，那是別的文件裡的名稱。

完整重寫存檔時，內容與名稱都不會留在這些地方。例外是附件清單以外的多層名稱樹（例如多媒體註解的資源）：節點的 `/Limits` 仍可能寫著這個名稱。頁面文字或書籤裡寫到的檔名是文件的內容，不會動。內容相同、但存成另一個串流的附件不受影響。

**另有用途就拒絕**：改之前先掃過整份文件一次，記下要改的地方；檔案規格以外的東西也指向這個串流時（例如同時是頁面的內容），刪除會連它一起拿掉，所以回 `corrupted`，文件不變。帶有 `/EF` 的字典，種類要是 `/Filespec`（或沒有寫）才可能是檔案規格，串流一定不是。有些軟體會在檔案規格裡加自己的鍵，所以在該放檔案規格的地方（`/Names` 清單、`/AF`、附件註解的 `/FS`）就算有別的鍵也認得；在其他地方，要只有標準列出的鍵才算。其餘的，例如帶有 `/EF` 的頁面或資源，算另有用途。刻意做成這樣的檔案仍可能騙過它：沒有寫種類、又放在上面那些地方的資源字典或註解，會被當成檔案規格一起拿掉。

掃描整份文件在很大的文件上要幾十秒，所以這個編輯用較長的時限（`takes_long`）。陣列一次整理完，不逐項刪除：同一個檔案在一個陣列裡列了幾十萬次時，逐項刪除要好幾分鐘。

**在檔案後面加上變更的文件例外**：已簽章或有簽章欄位（`/SigFlags`）的文件這樣存檔（[saving.md](saving.md)），附件不再列出，但內容仍留在檔案較早的部分。worker 列清單時就以存檔用的同一個條件判斷（`staysInFile`），刪除前的確認視窗會說明。清單另有 `annotations`，是頁面上有幾個圖示會跟著移除，確認視窗也會說。

### 名稱樹

修改前先把整棵名稱樹讀到底，再寫成一個依位元組排序的節點。列出時可以略過的問題，在這裡是錯誤：節點重複或成環、超過 32 層、`/Kids` 或 `/Names` 不是陣列、名稱沒有對應的檔案、鍵不是字串。這時回 `corrupted`，文件不變；若照樣改寫，沒讀到的附件會不見。超過 100,000 個名稱回 `limitExceeded`。既有的鍵與檔案規格照原樣保留。

附件的 `limitExceeded` 一定在改變文件之前發生，所以主行程不會因此重新開啟文件；改了之後才失敗的（例如頁面變得過大）回 `internal`，文件會重新開啟。有密碼的文件重新開啟時會再問密碼，不該為了「附件滿了」這樣。

### 復原與當機

- 復原會重新開啟文件，再套用先前的編輯，附加的檔案也要再送一次。一個訊息最多 80 MiB，放不下的編輯在 `Revert` 之後逐一送出（`revert_in_worker`）；中途失敗時，文件在下一個請求前重新開啟。
- 復原日誌放不下附加的檔案，記到第一個 `AddAttachment` 之前為止，規則同插入其他檔案的頁面（[crash-recovery.md](crash-recovery.md)）。日誌裡沒有那個檔案的名稱與內容。`DeleteAttachment` 只有編號，照常記錄。

上方的安全提示描述的是開啟的檔案，不因新增或刪除附件而改變；存檔後重新開啟才會更新。

### 測試

- worker（`engine/attachments.rs`）：空文件、三層名稱樹、同名、掛在多處（含直接寫在頁面裡的註解、`/AF`、回覆、彈出視窗）、權限、十一種損壞的名稱樹、數量上限、重複套用得到相同編號、刪除後名稱可能留下的八種結構、旁邊該留下的內容、串流另有用途、帶有 `/EF` 的頁面與串流、有自己的鍵的檔案規格、列了很多次的檔案、清單上的圖示數與是否留在檔案裡。
- 主行程（`documents.rs`）：新增、存檔、刪除、復原、重做、worker 重啟、檔案太大或讀不到、沒有權限、超過一個訊息的復原、復原日誌、有密碼的文件附件滿了、刪除後頁面過大。
- 前端（`AttachmentsPanel.test.tsx`）、無障礙（`AccessibilityComponents.test.tsx`）、E2E（`attachments.spec.ts`）、fuzz（`edit_document`）。
