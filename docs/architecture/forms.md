# 表單填寫與扁平化（B2-09）

工作卡 [#98](https://github.com/winner0988/Pdf-reader/issues/98)；規格 §6「互動表單填寫」；[ADR 0001](../adr/0001-sandboxed-form-js.md)與 [ADR 0021](../adr/0021-form-scripts-in-worker.md)（表單腳本，見「表單腳本」）。編輯的共通做法（指令、復原、存檔、崩潰復原）見 [ADR 0013](../adr/0013-editing-and-saving.md)、[page-management.md](page-management.md)、[saving.md](saving.md) 與 [crash-recovery.md](crash-recovery.md)；註解的做法見 [annotations.md](annotations.md)。

這份文件說明 worker 與主行程的部分，以及畫面（頁面上的輸入元件、`Tab` 順序、「扁平化表單…」，見「畫面」）。

## 不經同意不執行任何腳本

- 開啟的文件從不打開 JavaScript。用 `setFieldValue` 填寫欄位時 worker 也不通知欄位的腳本（`ignore_trigger_events`）。唯一會執行腳本的是下面的「表單腳本」，在使用者啟用後做的副本裡。
- 欄位有腳本時（`/AA` 的格式化、檢查、計算、按鍵，或按鈕的 `/A`，欄位自己或它上面的任何一層都算），`FormField.hasScript` 為真，腳本不能執行時畫面據此說明（`forms.scriptNotRun`）。
- 送出表單、匯入資料等按鈕不在列出的欄位中（只列文字欄位、核取方塊、選項按鈕、下拉選單與清單方塊），維持封鎖（MVP-11）。
- XFA 表單與簽章欄位不處理；有簽章的文件不能扁平化。

## 文件有沒有表單

`DocumentInfo.hasForm`：文件有表單且至少有一個欄位（`/AcroForm` 的 `/Fields` 不是空的）；畫面據此提供「扁平化表單…」。扁平化之後為假；復原回來又為真；扁平化後存檔，新檔沒有表單，之後也是假。

## 列出欄位（`get_page_fields`）

回傳 `FormField[]`：

| 欄位 | 內容 |
|---|---|
| `id` | 欄位的 widget 在文件中的物件編號（`FieldId`）。編輯、存檔後不變（存檔不重新編號，見 [annotations.md](annotations.md)「註解的識別碼」） |
| `group` | widget 所屬的欄位（往上第一個有名稱的）。選項按鈕群組的每個按鈕都一樣，其他欄位就是它自己；畫面用它把選項按鈕分組 |
| `kind` | `text`、`checkbox`、`radio`、`combo`、`list` |
| `rect` | 頁面空間（PDF 點，左上角為原點） |
| `label` | 欄位的提示文字（`/TU`），沒有時用欄位名稱 |
| `value` | 文字欄位的文字；下拉選單與清單方塊選的選項值；核取方塊與選項按鈕的狀態（`onValue` 或 `Off`，以外觀狀態 `/AS` 為準，沒有時用欄位的 `/V`） |
| `onValue` | 核取方塊與選項按鈕打開時的狀態名稱（外觀中 `Off` 以外的那個）；選項按鈕群組的每個按鈕各有一個 |
| `options` | 下拉選單與清單方塊的選項（`/Opt`：值與顯示的文字） |
| `readOnly`、`required`、`multiline`、`password`、`editable`、`multiSelect`、`maxLen`、`hasScript` | 欄位的旗標與限制 |

- 不列出：隱藏的欄位（`/F` 的 Hidden、NoView、Invisible）、按鈕與簽章欄位。
- `readOnly` 也包括 app 無法正確處理的欄位：可以複選的清單方塊、值太長被截斷的欄位、沒有「打開」外觀的核取方塊與選項按鈕。
- worker 的輸出一律當成不可信任的資料，主行程再以 `validate` 檢查：
  - 文字（提示、值、選項）清理成只有文字：控制字元（換行除外）與看不見的格式字元去掉；單行欄位的換行變成空白；使用者自己的空白保留；
  - 每頁最多 `LIMITS.maxFieldsPerPage`（5,000）個欄位、每個欄位最多 `LIMITS.maxFieldOptions`（1,000）個選項、值最多 `LIMITS.maxFieldValueBytes`（16 KiB）；
  - 編號不重複、範圍是有限值。

## 表單腳本（B3-07，#238）

[ADR 0021](../adr/0021-form-scripts-in-worker.md)。這一節是 worker 與 IPC；問使用者、在輸入時呼叫這些命令的畫面是 #908。**在 #908 之前，app 不會呼叫它們，使用者看到的和以前一樣：計算欄位不會自己更新。**

### 命令

| 命令 | 做什麼 |
|---|---|
| `get_form_scripts` | 只看、不執行。`state`：`none`（沒有欄位腳本；只有文件層級的腳本也是 `none`，不能啟用）、`off`（可以啟用）、`tooLarge`（超過上限，不能啟用）、`notAllowed`（作者禁止填寫表單）、`on`、`stopped`（在這個分頁停止過，不能再啟用）。`fields`：有腳本的欄位；`calculates`：表單有計算順序 |
| `enable_form_scripts` | 使用者同意之後呼叫。只對這一份文件、到關閉為止。狀態是 `none` 或 `stopped` 時主行程拒絕，回傳 `notEnabled`，不只靠畫面不提供 |
| `run_field_event` | 使用者在欄位裡做的一件事：`keystroke`（打了一段字，還沒送出）或 `commit`（送出一個值） |

`calculates` 與 `fields` 分開，因為使用者輸入的欄位常常自己沒有腳本，只有總計有（語料 `form-calculation-total-only.pdf`）。`calculates` 為真時送出值也要走 `run_field_event`，總計才會更新。

### 執行什麼

- **`commit`**：`K`（`willCommit` 為真）→ `V` → 寫入值 → 依 `/CO` 的順序執行每個 `C`（每個欄位最多一次）→ 值有變的文字欄位執行 `F`，得到顯示的文字。核取方塊與選項按鈕沒有 `K`、`V`。
- **`keystroke`**：只執行那個欄位的 `K`，回傳要打進去的字與選取範圍，不改變文件。**頁面送幾次就執行幾次**：每打一個字送一次，或只在送出時才送 `commit`，都可以；`commit` 一定會再執行一次 `K`，所以不送 `keystroke` 也不會漏掉檢查。
- **`K` 或 `V` 拒絕**：`accepted` 為假，文件什麼都不改。
- 只從 `/AcroForm /Fields` 往下找欄位；腳本可以在欄位自己或上面的任何一層。其他動作永遠不執行，見 [active-content.md](active-content.md)。
- **啟用時**：MuPDF 執行文件層級的腳本（欄位腳本用的函式定義在那裡），接著照 `/CO` 把每個計算欄位算一次，啟用之前填的值因此也反映到總計。兩者改變的欄位合成**一個**可以復原的編輯，在回傳的 `changedFields` 裡，上限和事件相同。整個請求（文件層級的腳本加一次計算）一起受一次 2 秒的上限；做副本是另一個請求，不算在內。逾時、改變太多或寫不進文件時，什麼都不改，腳本維持關閉。
- 已經啟用時再呼叫一次 `enable_form_scripts`，會重新做一次上面的事：頁面停用過一陣子再啟用，中間填的值才會算進去。
- **計算只看 `/CO`**：有 `C` 但沒有列在 `/CO` 的欄位永遠不會被計算，所以不算在 `calculates` 裡；它沒有別的腳本時，也不在 `fields` 裡。
- **停用**：頁面改回送 `setFieldValue` 就可以，不需要另外的命令。開啟的文件的 JavaScript 是關的，所以 `setFieldValue`、復原、重做、畫頁面與存檔不會觸發任何腳本或計算，不論腳本是否啟用。`get_form_scripts` 仍然回答 `on`，直到文件關閉或腳本被停止；使用者選了停用要由頁面自己記住。

### 在副本裡執行

- 開啟的文件的 JavaScript 永遠是關的。啟用時 worker 把文件寫成記憶體裡的副本（物件編號不變，最大 `MAX_SCRIPT_COPY_BYTES` 128 MiB），在副本裡打開 JavaScript。所以畫頁面、存檔、復原都不可能執行到腳本。
- 做副本也是寫出文件，所以下一個編輯之前，文件會先重新開啟（`Reopen`，#1017，見 [saving.md](saving.md)）。副本留著：物件編號已經確認相同，腳本自己的變數不會因此消失；格式腳本做出來的顯示文字也帶到重新開啟的文件。已簽章、以密碼開啟而 app 沒有記住密碼的文件，啟用腳本之後就和匯出過副本一樣，要先復原一次（這時會問密碼）才能儲存。
- 做副本會讀到文件的每個物件，可能讓 MuPDF 這時才修復損壞的檔案並丟掉未儲存的編輯（#958，見 [saving.md](saving.md)「開啟之後才發現的損壞」），所以先檢查：會少東西就不做副本、回報 `damaged`，編輯都還在。腳本已經啟用、之後要重做副本時遇到這種情況，就關掉腳本並回 `notEnabled`，頁面改成直接填值。
- 每個事件之前，副本的欄位值先改成和文件一樣；上一次腳本留下的東西就沒有了。
- 事件之後，worker 比較副本前後的欄位值，回傳有變的（`changedFields`）。主行程把它們做成**一個**編輯 `setFieldValues`。副本的其他改變都不會帶回來。
- 不帶回來的：密碼欄位、按鈕與簽章欄位；下拉選單與清單方塊沒有的選項；核取方塊沒有的狀態。文字經 `clean_field_text` 清理並截短到 `LIMITS.maxFieldValueBytes`。
- 文件有填值以外的編輯、復原或重做之後，下一個事件之前重新做一份副本（使用者不必再同意）；這時文件層級的腳本與計算會再執行一次，但它們改的欄位值不帶回來，復原因此不會被蓋掉。

### 上限與失敗

| 情況 | 結果 |
|---|---|
| 腳本（欄位的四種加上文件層級的）解開後合計超過 1 MB，或欄位太多、太深走不完 | `state` 是 `tooLarge`；啟用回傳 `limitExceeded`。一超過就不再看下一段；但單一串流目前仍是整段解開才知道長度（解開前就超過的不解），因為 MuPDF 的 Rust 綁定沒有「最多讀這麼多」的介面。ADR 0045 要求邊解邊算，**合併 #238 前要補上**（`decoded_len`） |
| 一個請求超過 2 秒（`LIMITS.formScriptTimeoutMillis`） | `stopped`、`reason: timeout`。主行程結束 worker，重新開啟文件並套用已有的編輯，狀態變成 `stopped`；這次事件什麼都不改。以密碼開啟的文件：app 記住了密碼（ADR 0017）就自己重新開啟；沒有記住就由分頁再問一次密碼，因為主行程不保留輸入過的密碼 |
| worker 當掉 | `stopped`、`reason: workerFailed`，其餘同上 |
| 改變的欄位超過 1,000 個或文字超過 1 MiB | `tooManyChanges`，什麼都不改 |
| 還沒啟用，或因上面的原因關閉了 | `notEnabled`，什麼都不執行 |
| 腳本丟出例外，或超過 MuPDF 的步數上限（1,000 萬） | MuPDF 結束那一段腳本，不告訴呼叫端，事件照常往下走（和「沒有拒絕」一樣）。結果仍然是一個可以整個復原的編輯 |
| 腳本要求對話框、列印、開網址、寄信、送出表單、選單命令 | 不做；`blockedActions` 列出種類（每種一次），不含腳本給的文字或網址 |

**已停止**記在主行程的分頁狀態（`Tab::scripts_stopped`），不在 worker 或文件裡：worker 重啟、文件重新開啟、再輸入密碼之後都還在，直到分頁關閉。跑不完的腳本因此不會被反覆啟用。

已知限制：腳本逾時到文件重新開啟之間，如果 app 當掉，可能遺失當筆輸入（ADR 0045）。

### 復原、重做與崩潰復原

`setFieldValues` 記的是結果：每個欄位的值，與腳本格式化後顯示的文字（`shown`）。復原一次，輸入的欄位和總計一起回去。復原、重做、worker 重啟、崩潰復原都只把記下的值寫回去，**不執行腳本**，腳本啟用中也一樣。日誌裡的 `setFieldValues` 和 worker 回傳的一樣當成不可信的資料再檢查一次。舊版 app 不認得這種編輯，會忽略整份日誌（留在原處），文件照檔案原樣開啟。

### 顯示的文字（`FormField.shown`）

- 值是 `42.5`、格式腳本要顯示 `42.50` 時，`/V` 存 `42.5`，外觀畫 `42.50`，`shown` 是 `42.50`。存檔後，其他閱讀器看到的也是這樣。
- `shown` 只在這次開啟期間知道；存檔後重新開啟，`shown` 是空的，檔案裡的外觀還在。

### 和 Acrobat 不同的地方

- 只有文字欄位的 `F` 有作用；下拉選單顯示選項本來的文字。
- 還沒送出的 `keystroke` 裡，腳本改的其他欄位不會帶回來。
- 腳本算出來的值不受 `maxLen` 限制；使用者輸入的仍然受限。

## 編輯指令

都是 `apply_edit` 的 `Edit`：記入編輯歷史（可以復原、重做）與崩潰復原日誌，存檔時才寫入檔案。

| `Edit` | 內容 |
|---|---|
| `setFieldValue { page, field, value }` | 設定欄位的值 |
| `setFieldValues { changes }` | 表單腳本的結果，一次設定多個欄位的值與顯示的文字，全部成功或都不改。只由主行程產生（見「表單腳本」）；頁面送來就拒絕 |
| `resetForm` | 清除表單，把可填寫的欄位恢復為 `/DV` 或清空 |
| `flattenForm` | 把表單變成頁面內容 |

**`setFieldValue`**：值最多 `LIMITS.maxFieldValueBytes`，除了換行不能有控制字元或看不見的格式字元；可以是空的（清除欄位）。worker 再依欄位檢查，不符合時什麼都不改變：

- 欄位必須在那一頁、列在清單中、不是唯讀、不是密碼欄位（`/Ff` 第 14 位元）；密碼欄位一律回傳 `InvalidEdit`（依 ISO 32000-1 表 228，密碼欄位的值不應存進 PDF，避免以明文寫入 `/V` 與外觀串流；由 worker 從檔案旗標判定，不信任前端送來的資訊）；
- 文字欄位：單行欄位不能有換行；不能超過 `maxLen` 個字元；
- 下拉選單與清單方塊：必須是其中一個選項，或（可編輯的下拉選單）任何文字，或空的；寫入檔案的是選項原本的值；
- 核取方塊：`onValue` 或 `Off`；選項按鈕：只能是它自己的 `onValue`（打開，同一群組的其他按鈕關掉）。

**核取方塊與選項按鈕的狀態**：

- MuPDF 的 `set_value` 只改這個 widget，且把 `/V` 寫成文字；選項按鈕因此不會關掉同群組的其他按鈕。所以 worker 自己做：從這個 widget 往上找到有名稱（`/T`）的欄位，把底下每個 widget 的 `/AS` 設為該狀態（外觀中沒有這個狀態的設為 `Off`），再把欄位的 `/V` 寫成**名稱**（其他閱讀器期待的型別）。
- 群組的深度與 widget 數有上限（循環或過大的表單回 `TooComplex`）。

**文字欄位、下拉選單與清單方塊的外觀（#865）**：

- **語言與中文字型**：`fill` 在呼叫 `widget.update()` 前檢查欄位階層（可繼承的 `/Lang`）與文件目錄（`/Catalog /Lang`）；兩者皆未指定時，暫時在欄位標頭寫入 `/Lang (zh-Hant)`，讓 MuPDF 產生外觀時為漢字選用 Adobe-CNS1 的 `/Ming`（`UniCNS-UTF16-H`）而非預設的 Adobe-Japan1 `/Mincho`，更新完隨即移除，不修改文件目錄的 `/Lang`，也不在沒有設定語言的欄位留下 PDF 2.0 的 `/Lang`。文件或欄位已有 `/Lang` 時原樣交給 MuPDF。
- **中英文之間的半形空白**：MuPDF 的 `next_text_walk` 會讓空白沿用前一個字的文字系統，使中文字後的半形空白落進 CJK 字型（`<0020>`）並以全形寬度（1 em）排版。外觀產生後，worker 解析 `BT ... ET` 的字形序列，將落進 CJK 字型的半形空白改以欄位 `/DA` 對應的 Base-14 拉丁字型輸出（純中文夾空白時一併補上 `/Resources /Font` 的拉丁字型），並以同一個 Base-14 字型的字寬重算自動字級（`0 Tf`）、置中／靠右對齊、多行自動換行與固定格數（comb）位置。
- **清單方塊的選取底色**：MuPDF 產生清單方塊外觀時不會標示選取項目。worker 依 `/TI`（捲動起點）、`/Opt` 匯出值、字級、框線與換行數算出選取列的範圍，在 `BT` 之前（背景與裁切框之後、文字之前）畫出選取底色矩形；未選取或選取列捲出 `/TI` 之上時不畫。

**`flattenForm`**：MuPDF 的 `bake` 把每個欄位的外觀併入它的頁面，欄位連同 `/AcroForm` 一起移除；之後完整重寫的存檔不再包含欄位，頁面上仍看得到填好的值，文字也找得到（有測試）。

- 有簽章的文件拒絕（簽章會失效）。
- 這是一個可以復原的編輯；「另存新檔」由畫面接著提供。

**`resetForm`**：對每一頁列出（最多 `MAX_FIELDS_PER_PAGE` 個）且非唯讀、非密碼的欄位，先計算並驗證所有目標值再套用，不執行任何腳本（密碼欄位不動檔案裡原本由其他程式寫入的值，也不寫入 `/DV`；前端「清除表單」會一併清掉密碼輸入框裡的值）：

- 有 `/DV`（沿 `/Parent` 最多走 `MAX_FIELD_DEPTH` 層）時，先經過與 `setFieldValue` 相同的檢查（`check_field_value` 長度與字元、單行、最大字數、選項、核取狀態），通過才設；沒有 `/DV` 或檢查不通過時清空（文字框空字串、下拉選單與清單方塊空字串、核取方塊與整組選項按鈕 `Off`；`setFieldValue` 對選項按鈕仍只接受 `onValue`）。
- 一次編輯、可以復原；有簽章的文件處理與 `setFieldValue` 相同（不拒絕，存檔時增量更新）。套用中途若發生內部錯誤或超出複雜度上限回傳錯誤，主行程標記文件遺失並從原檔重播先前的編輯還原。

## 權限（MVP-19）

`DocumentPermissions.fillForms`：`/P` 的第 9 位元（修訂版 3 以上）或第 6 位元（註解，它涵蓋填寫表單）有一個設定就允許；修訂版 2 沒有第 9 位元（它是保留位，一律是 1），只看第 6 位元。沒有權限時主行程拒絕 `setFieldValue`、`resetForm` 與 `flattenForm`，欄位仍然列出。以擁有者密碼開啟時全部允許（#88）。見 [encryption.md](encryption.md)「權限」。

## 畫面

`src/features/forms/`；使用者看到的行為見 [screen-map.md](../ux/screen-map.md) 的「表單」。

- **輸入元件**：頁面本身是連欄位一起畫的（見 [rendering.md](rendering.md)「頁面上畫什麼」），`PageFields` 為每一頁再放一層，每個欄位一個原生元件，蓋在畫好的欄位上，所以背景是不透明的（透明的話，欄位的字會看到兩份），位置由 `rect` 換算（和連結層、註解層一樣，縮放與旋轉時位置正確）：文字框（多行用 `textarea`，密碼欄位用 `type="password"`）、核取方塊、選項按鈕、下拉選單（`select`；可以自己輸入的用 `input` 加 `datalist`）、清單方塊（`select` 加 `size`）。它們放在頁面圖片旁邊，不在圖片裡面（圖片對輔助科技是一張圖，會把裡面的元件藏起來）。
- **順序與名稱**：DOM 順序就是 worker 列出的順序（頁面自己的順序），所以 `Tab` 依欄位順序移動；選項按鈕群組共用一個 `name`，是 `Tab` 的一站，方向鍵在群組內移動。同一個選項在多處出現時，各處顯示相同的勾選狀態，只有一個可編輯的按鈕使用群組名稱。點選另一處時，由取得焦點的按鈕接替。每個元件的可讀名稱是 `label`（選項按鈕加上它代表的選擇，`forms.choice`）；必填欄位有 `aria-required`，空的時候紅框並有 `aria-invalid`。
- **值何時送出**：文字欄位在使用者離開（失焦，或按 `Enter`；多行欄位按 `Ctrl+Enter`）時送出，`Esc` 放棄剛輸入的；核取方塊、選項按鈕、下拉選單與清單方塊在選擇的當下送出。輸入到一半時頁面離開畫面夠遠而被移除（虛擬滾動，見 [rendering.md](rendering.md)；關閉「連續捲動」時換一頁就會），也算離開欄位，在移除的同一刻送出（#996）：瀏覽器會送出 `blur`，但 React 自己移除元件的期間不處理事件，不會呼叫 `onBlur`，所以由 `useDraft` 處理。送出之後文件有了新的代號，畫面重新載入欄位，但舊的欄位留在原位直到新清單到來，所以使用者所在的輸入框不會被換掉、焦點不會丟失。送出到文件有這個值之前，畫面顯示使用者輸入的值（草稿）；失敗時草稿放棄，回到文件的值，狀態列說明（`forms.failed`，編輯太多時 `pages.saveFirst`）。
- **草稿何時結束**（#990，`fieldDrafts.ts`）：每個欄位只留最後送出的值；同一個欄位的元件不論種類都共用一個（`group`，可以在不同頁），因為文件裡也只有一個值。編輯送出時記下當時的文件代號，讀到更新的文件後就一律顯示文件的值，所以復原、清除表單後不會再出現舊的草稿；較早的回覆不會蓋掉還在排隊的值。正在輸入的文字另外存放在欄位的元件裡，離開欄位前不受任何回覆影響。表單的腳本可能把值改回去（`onEdit` 回答 `false`，#908）：這時不一定有更新的文件，所以草稿直接結束。文件在送出途中被換掉、值改用新代號再送一次時，記下的代號跟著更新。
- **密碼欄位**（#864）：密碼欄位（`password`）輸入的值只留在這個分頁的輸入框裡，不呼叫 `setFieldValue`，不進編輯歷史、日誌、復原或崩潰還原，存檔、扁平化、列印與匯出的結果都不含輸入的值；欄位提示（`title` 與聚焦時的狀態列提示）說明「密碼欄位的值不會存進檔案」（`forms.passwordNotSaved`）。「清除表單」會一併清空密碼輸入框裡的值；檔案裡原本由其他程式寫入的值不刪也不改。
- **唯讀與權限**：唯讀的欄位、或作者不允許填寫表單（`fillForms`，MVP-19）時，文字框是 `readonly`（仍可選取、複製），其他元件 `disabled`；`title` 說明原因。
- **腳本的啟用**（#908，ADR 0045）：`formScripts.ts` 的 `TabFormScripts` 是一個分頁的狀態，`status` 是 `off → enabling → on`，可以回到 `off`，或停在 `stopped`；不寫入任何地方，文件換代號、重新開啟都還在。`PageFields` 在內容改變時呼叫 `changed(field)`，由 `changeOffersScripts` 決定要不要顯示提示列（`calculates` 為真時任何欄位，否則只有 `fields` 裡的；主行程還沒回答時先記下）；`FormScriptsBar` 顯示提示與原因，狀態列的入口可以隨時啟用或停用。`useFormScripts.ts` 的 `fill` 在使用者離開欄位時決定值要送到哪裡：啟用（或正在啟用）時送 `run_field_event`，否則送 `setFieldValue`，不會兩個都送。啟用、事件與一般填寫都排在同一個 `FieldEdits`，所以啟用之前的值先進文件並由重算帶入，之後的值才交給腳本。腳本停止、檔案有損壞（錯誤 `corrupted`，在頁面上和停止一樣，這個分頁不再提示）、改變太多或沒有啟用時，改用 `setFieldValue` 送出同一個值；文件因此需要重新輸入密碼時，連同還沒離開欄位的輸入，等解鎖後再送；密碼畫面說明這些內容還沒放進文件，取消就會遺失。`run_field_event` 本身失敗時也改用 `setFieldValue` 送出同一個值，並把腳本停用（`notRun`）。「正在輸入」與「已送出」分開記（見上面的「草稿何時結束」），前一個值的結果不會蓋掉後來的輸入。輸入到一半時欄位被移除，也照這個規則送給腳本（#996）；沒有啟用腳本時，檔案已經關閉（例如 worker 結束而文件要重新輸入密碼）就送不出去，輸入到一半的內容不會保留。`get_form_scripts` 回答 `on` 而這個頁面沒有啟用過（頁面重新載入）時當成停用，可以再啟用一次；回答 `stopped` 時直接說明原因，不提示。密碼欄位的值不進文件，所以不算。匯入表單資料不經過 `PageFields`，不觸發提示也不計算（匯入之後要不要，見 [#953](https://github.com/winner0988/Pdf-reader/issues/953)）。腳本想做的表單以外的事（`BLOCKED_SCRIPT_ACTIONS`）由 `SecurityBanner` 寫出。
- **快捷鍵**：文字框內只保留 `Ctrl` 組合鍵與 `Esc`（見 screen-map「快捷鍵」）；下拉選單與清單方塊內，單鍵（方向鍵、`Home`、`End`…）是用來選擇選項的，不當成捲動或跳頁（`registry.ts` 的 `isChoiceList`）。點在欄位上不會開始選取頁面的文字（`useTextSelection`）。
- **扁平化**：「⋯」→「扁平化表單…」只在文件有表單（`hasForm`）時出現；作者不允許時停用並說明。對話框（`FlattenDialog`）說明欄位會成為頁面的一部分、可以復原，按「扁平化並另存新檔…」後送出 `flattenForm`，接著直接問另存新檔的位置（用的是這個編輯產生的新文件）。取消另存對話框時文件仍是扁平化、未儲存的狀態，可以復原。
- **清除表單**：「⋯」→「清除表單…」在「扁平化表單…」旁邊（及命令面板），沒有欄位或作者不允許時停用並說明。點擊後由 `FormSource` 計算各頁可填寫欄位數（跳過唯讀、同組選項按鈕計為一個），於 `ResetFormDialog` 說明將清除的欄位數與可復原後送出 `resetForm`。
- **匯出表單資料（B9-05，#905，ADR 0042）**：「⋯」→「匯出表單資料…」在「清除表單…」旁邊（及命令面板）。
  - **流程**：點選後先經 `FieldEdits.whenSettled` 送出正在輸入的欄位，再以最新 `DocumentId` 呼叫 `export_form_data`；主行程檢查作者複製權限（MVP-19），向文件的 worker 送 `FormDataExport`；worker 列出整份文件 app 會列出的欄位（不含隱藏／`NoView`／不可見、按鈕、簽章欄位與**密碼欄位**），回傳完整階層名稱（沿 `/Parent` 串起 `/T`，以 `.` 分隔）、種類與目前值（含尚未儲存的填寫；核取方塊與選項按鈕取狀態名稱、選項取 `/Opt` 原本的值，同群組多個 widget 優先取非 `Off` 狀態）；主行程以 `ExportedFormData::validate` 檢查名稱與值、不重複、欄位最多 10,000 個、每個值最多 `MAX_FIELD_VALUE_BYTES`（16 KiB）、合計最多 16 MiB（超限截斷並設 `truncated`）；沒有可匯出欄位時回 `Empty`（狀態列提示且停用選單並標示「沒有可匯出的欄位」）；否則開啟系統另存對話框（`.fdf`、`.xfdf`、`.xml`、`.csv`，建議 `<原檔名>.fdf`，擋原檔），依副檔名或選擇的篩選器決定格式，由主行程產生檔案內容（`ipc_contract::form_data`）並以暫存檔改名原子化寫入，狀態列說明匯出幾個欄位。
  - **選了兩項以上的清單**：`/V` 是兩個以上值的陣列時，這四種格式的寫法都只有一個值，所以不寫這個欄位，改以 `severalChoices` 計數，狀態列以警告的樣子說明有幾個沒有匯出（不寫成空白，空白等於「沒有選」）；陣列只有一個值時照一般的值匯出。文件只有這種清單時不開啟另存對話框，改在狀態列說明原因，選單仍可使用。
  - **隱私保證**：FDF `/F` 與 XFDF `<f href>` 只寫純檔名、不寫路徑；所有格式皆不寫 `/ID`、`<ids>`、作者、時間、任何動作或腳本。
  - **四種格式**：
    - **FDF**（`%FDF-1.2`）：`/FDF << /Fields [...] /F <FEFF...> >>`，欄位名稱依 `.` 拆成 `/Kids` 階層，字串（`/T`、`/F` 與文字／選單 `/V`）一律以帶 BOM 的 UTF-16BE 十六進位（`<FEFF...>`）寫出；核取方塊與選項按鈕的 `/V` 寫成 PDF Name，非可列印 ASCII（`0x21..=0x7E` 以外）、`#` 與 PDF 分隔符以 `#XX` 跳脫。
    - **XFDF**（ISO 19444-1，UTF-8 無 BOM）：`<xfdf xmlns="http://ns.adobe.com/xfdf/" xml:space="preserve">`，`<f href="檔名"/>`，`<fields>` 依 `.` 階層巢狀輸出 `<field name="..."><value>...</value></field>`，所有屬性與文字皆經 XML 1.0 清理與跳脫。
    - **XML**（Acrobat「匯出資料」，UTF-8 無 BOM）：根元素 `<fields xmlns:xfdf="http://ns.adobe.com/xfdf-transition/" xml:space="preserve">`，依 `.` 階層為每一段產生巢狀元素；**元素名稱改寫規則**：若該段已是合法的 XML 1.0 NCName（不含 `:`）且不以不分大小寫的 `xml` 開頭，直接使用原段作為標籤名稱（支援中文標籤）；否則先將所有非 XML NCName 字元（含空白、`/`、`[`、`]`、`<`、`&`、`:` 等）取代為 `_`，若結果為空、開頭不是合法的 XML NCName 起始字元（例如數字或 `-`），或開頭不分大小寫為 `xml`，則在最前面補一個 `_`，並於該元素加上 `xfdf:original="<原段>"` 屬性保留完整原名。
    - **CSV**（RFC 4180，UTF-8 帶 BOM、CRLF 換行）：第一列為所有欄位的完整名稱，第二列為對應值；每個儲存格（名稱與值）在加雙引號前先經公式防注入處理（ADR 0043）：以 `=`、`+`、`-`、`@`、Tab（U+0009）或 CR（U+000D）開頭，或以一個以上 `'` 接著上述觸發字元開頭者，於最前面加一個 `'`（匯入時對一個以上 `'` 接著觸發字元者去掉第一個 `'`，兩者互為反函數而可逆）；含 `,`、`"`、`\r` 或 `\n` 的欄位以雙引號包覆，內部 `"` 重複為 `""`。
- **匯入表單資料（B9-05，#905，ADR 0042）**：「⋯」→「匯入表單資料…」在「匯出表單資料…」旁邊（及命令面板）；沒有表單或作者不允許填寫表單時停用並說明。
  - **流程**：先經 `FieldEdits.whenSettled` 送出正在輸入的欄位，再呼叫 `pick_form_data_import`。
    1. 主行程檢查權限、開啟檔案選擇（四種副檔名），在開啟的 handle 上檢查是一般檔案且 ≤ `MAX_FORM_DATA_BYTES`（16 MiB），最多讀上限加一個位元組；格式只看副檔名，認不得就拒絕（`UnknownFormat`）。
    2. 這份文件的 worker 以 `ParseFormData` 解析，把值對應到欄位並逐一以 `setFieldValue` 的規則檢查，**不改文件**，回傳值、widget 的位置、各原因略過的數目與沒有讀取的項目數。
    3. 主行程驗證回應，比對檔名（只比最後一段，不分大小寫），保管資料並給一個編號（`imports.rs`，和匯入註解共用）。前端只拿到編號、數目與兩個檔名，拿不到路徑與值。
    4. 對話框（`ImportFormDataDialog`）說明會填入幾個、略過幾個與原因；檔名不同時先問。確認後送出 `importFormData { import }`，worker 一次填完，`Ctrl+Z` 一次拿掉全部。
  - **解析之後文件有了別的編輯**：`apply_edit` 以 `InvalidArgument` 拒絕，請使用者重新選擇檔案。
  - **對應**：以完整名稱比對，大小寫要相同；同一個名稱的每個 widget（可能在不同頁）一起改。核取方塊與選項按鈕的值是狀態名稱（`Off` 是取消），選單與清單的值是 `/Opt` 原本的值。以下略過並計數（`FormDataSkipCounts`）：沒有這個名稱、隱藏、唯讀、按鈕、簽章、密碼欄位、值不符合 `setFieldValue` 的檢查。
  - **讀取器**（`crates/pdf_worker/src/engine/form_data/`，`#![forbid(unsafe_code)]`，不遞迴）：
    - **FDF**（`fdf.rs`）：開頭必須是 `%FDF-1.`；從 trailer 的 `/Root` 找到 `/FDF`，只讀 `/Fields`（`/T`、`/V`、`/Kids`）與 `/F` 的檔名；`/JavaScript`、`/A`、`/AA`、`/EmbeddedFDFs`、`/Annots`、`/Pages` 等不讀、不執行，只計數（`ignored`）。字串是 UTF-16BE（有 BOM）或 PDFDocEncoding。有串流、`/Encrypt`、找不到或成環的參照、超過 `MAX_FDF_OBJECTS`（200,000）或 `MAX_FDF_DEPTH`（32）時整個檔案拒絕。
    - **XFDF、XML**（`xml.rs`）：照 [ADR 0033](../adr/0033-xfdf-import.md)「XML 的規則」，並共用 `xfdf_import.rs` 的檢查；XFDF 只讀 `<fields>` 與 `<f href>`，不讀 `<annots>`；XML 以 `xfdf:original` 還原改寫過的名稱。值只讀得到一部分時（`<value>` 裡有別的元素、只有 `<value-richtext>`、XML 的文字夾在裡面的欄位中間）不填入，計入「值不符合規則」。
    - **CSV**（`csv.rs`）：UTF-8（可以有 BOM）、RFC 4180，剛好兩列；值前面的公式保護照 ADR 0043 還原。
    - 每一種：欄位最多 `MAX_FORM_DATA_FIELDS`（10,000）個，每個值最多 `MAX_FIELD_VALUE_BYTES`（16 KiB），名稱與值合計最多 `MAX_FORM_DATA_TOTAL_BYTES`（16 MiB），名稱重複就拒絕；FDF 中很多欄位共用的字串與名稱，每讀一次就算一次；超過上限時整個檔案拒絕，不匯入一半。
  - **一次匯入的大小**：要填的值在復原日誌裡的 JSON ≤ `MAX_FORM_IMPORT_BYTES`（3 MiB），widget 合計 ≤ `MAX_FORM_IMPORT_WIDGETS`（50,000），超過就拒絕（`TooMuchData`）。復原、重做、worker 重啟與當機還原都重播主行程保管或日誌裡的值，不再讀檔案。還原時日誌裡的匯入取代開檔後只讀過、沒有套用的同編號匯入（`Imports::restore`）。
  - **測試**：worker 的 `form_data/tests.rs`（每一條拒絕規則、剛好在上限與多一個）、`tests/form_data_import.rs`（四種格式匯出後匯入值相同、其他程式的檔案、略過的項目不變）；主行程的 `documents.rs`、`imports.rs`、`recovery.rs`；`Forms.test.tsx`、`ImportFormDataDialog.test.tsx`；E2E `forms.spec.ts`；fuzz `form_data_fdf`、`form_data_xml`、`form_data_csv`。樣本由 `tests/corpus/generate.py` 產生在 `tests/corpus/form-data/`。

## 建立與修改欄位（B7-05，#687）

依 [ADR 0030](../adr/0030-form-field-editing.md) 在文件的沙盒 worker 內建立、修改、移動、刪除表單欄位與調整頁面 Tab 順序，並提供唯讀屬性查詢與編輯模式畫面、屬性面板、「Tab 順序」面板與 E2E 測試。不新增新的 `unsafe` 程式碼或新的外部依賴。

### 唯讀查詢（`get_page_field_properties`）

`FormField`（`get_page_fields`）只列可見且可填寫的欄位，不含名稱、框線、底色、字型、對齊、隱藏欄位與未簽署的簽名欄，因此新增唯讀命令 `get_page_field_properties(doc, page_index)`（對應 worker 請求 `GetPageFieldProperties`、權限 `allow-get-page-field-properties`）：

- 主行程先檢查頁碼與權限（須同時允許 `modify` 與 `annotate`）；權限不足直接回傳 `Unusable { reason: NotAllowed }`。
- worker 檢查文件是否已簽章（`Signed`）、含有 `/AcroForm /XFA`（`Xfa`）或 `/AcroForm`／`/Fields`／欄位樹結構異常（`Malformed`），否則依頁面 `/Annots` 順序列出所有可編輯的欄位（`EditableFormField`，最多 `MAX_FIELDS_PER_PAGE` 個，包含隱藏欄位與未簽署的簽名欄），包含 `id`、`group`、`widget_count`、`kind`、`rect`、`has_script`、`password`、`ancestor_prefix` 與 `FieldPropertiesPatch` 對應的每一項目前值。
- 無法對應到 app 支援範圍的值（例如非 Base-14 字型、CMYK 顏色、超出範圍的框線粗細／字級／`/MaxLen` 或未知框線樣式／對齊）回傳「其他」（`Other` 或 `None`），畫面顯示「其他（不變）」，使用者未修改時不放進 patch。
- 嚴格唯讀不修改文件（比較去掉 trailer `/ID` 後的存檔位元組不變）；文件文字全部以既有清理函式與上限處理，主行程以 `PageFieldProperties::validate` 檢查；不改變 `get_page_fields` 的行為；已併入 `read_document` fuzz 目標並斷言通過驗證。

### 編輯指令與支援種類

都是 `apply_edit` 的 `Edit`（對應 `WorkerEdit`），記入編輯歷史與崩潰復原日誌，重播時（復原、重做、worker 重啟與崩潰還原）新建立的 widget 物件編號（`FieldId`）與原本一致；`DocumentInfo.hasForm` 依編輯歷史計算（`AddField` 後為真，即使先前曾執行 `FlattenForm`）：

| `Edit` | 內容 |
|---|---|
| `addField { page, fieldKind, rect, properties }` | 建立文字欄位（單行／多行／固定格數 comb）、核取方塊、選項按鈕（可加入既有群組 `radioGroup`）、下拉選單（可選 `editable`）、單選清單方塊或空白簽名欄；未指定名稱時自動選同類最小的未使用 ASCII 名稱（`Text1`、`Check1`、`Radio1`、`Choice1`、`List1`、`Signature1`） |
| `updateField { field, properties }` | 僅套用有指定的屬性（欄位層級如名稱、提示、旗標、選項、預設值套用到該欄位與所有 widget；widget 層級如列印／隱藏、框線、底色、`/DA` 字型與匯出值只套用到該 widget），未指定的屬性與既有 `/A`、`/AA` 原樣保留 |
| `moveField { field, rect }` | 移動或縮放 widget 並重畫外觀 |
| `deleteField { field }` | 從頁面 `/Annots` 與上層 `/Kids` 移除該 widget；僅在刪掉最後一個 widget 時才一併從 `/AcroForm /Fields` 與 `/AcroForm /CO` 移除欄位（`/CO` 變空時一併移除 `/CO`），並清理殘留參照 |
| `setTabOrder { page, fields }` | 只調整指定 widget 彼此在頁面 `/Annots` 的先後順序，其餘非 widget 註解與未列出的 widget 位置不變 |

### 上限（`crates/ipc_contract/src/limits.rs`）

| 常數 | 上限 | 理由 |
|---|---|---|
| `MAX_FIELDS_PER_PAGE` | `5,000` | 沿用表單填寫的每頁欄位上限 |
| `MAX_FIELD_OPTIONS` | `1,000` | 沿用下拉選單與清單方塊選項上限 |
| `MAX_FIELD_VALUE_BYTES` | `16,384`（16 KiB） | 沿用欄位值與預設值位元組上限 |
| `MAX_FIELD_NAME_BYTES` | `256` 位元組 | 比照 `MAX_SIGNATURE_TEXT_BYTES`，足夠 ASCII 與繁體中文欄位名稱或按鈕匯出值，並限制完整名稱與崩潰復原日誌大小 |
| `MAX_FIELD_TOOLTIP_BYTES` | `1,024` 位元組 | 比照 `MAX_TEXT_BYTES`，與 `FormField::label` 驗證上限一致 |
| `MAX_FIELD_MAX_LEN` | `16,384` 字元 | 比照 `MAX_FIELD_VALUE_BYTES`（純 ASCII 亦無法超過該位元組上限，且 `read_field` 原本即截斷至此上限） |
| `MIN_FIELD_SIDE_PT` | `8.0` pt | 比照 `MIN_ANNOTATION_SIDE_PT`，過小的 widget 看不到也抓不到 |
| `MIN_FIELD_BORDER_WIDTH_PT`–`MAX_FIELD_BORDER_WIDTH_PT` | `0.0`–`12.0` pt | `0.0` 代表無框線，`12.0` pt 涵蓋裝飾邊框且不致擠沒內距 |
| `MIN_FIELD_FONT_SIZE_PT`–`MAX_FIELD_FONT_SIZE_PT` | `4.0`–`144.0` pt（另允許 `0.0` 自動字級） | `0.0` 對應 PDF 自動字級（`0 Tf`），指定字級涵蓋 4–144 pt |

### 拒絕的情況與不變式

主行程先過 `Edit::validate` 與權限檢查，worker 在變更文件前完成所有檢查，被拒絕時**不改動文件**（比較去掉 trailer `/ID` 後的存檔位元組一致）：

- **權限**：主行程要求 `/P` 第 4 位元（`modify`）與第 6 位元（`annotate`）皆允許；以擁有者密碼開啟時全部允許（#88）。
- **文件結構**：有數位簽章、含有 `/AcroForm /XFA`、`/AcroForm` 不是字典、`/Fields` 不是陣列，或 `/Kids`／`/Parent` 有循環或過深（`MAX_FIELD_DEPTH`）時拒絕。
- **欄位規則**：重複的完整名稱（加入選項按鈕至既有群組除外）、名稱空白或含 `.`／控制字元、按鈕匯出值空白或為 `Off`、`rect` 非有限值／小於下限／超出頁面範圍、選項超出上限、comb 缺少 `/MaxLen` 或同時為多行、單行欄位預設值含換行或超出 `/MaxLen`、不可編輯的下拉選單／清單方塊預設值不在選項內、對既有密碼欄位設預設值、空白的 `UpdateField`、`SetTabOrder` 為空／重複／指定不存在於該頁的 widget，皆拒絕。
- **不寫入主動內容與安全字串**：`/DA` 僅由 worker 以型別化的 `FieldFont`（`Helv`、`TiRo`、`Cour`）、有限字級與 `Rgb` 組出，使用者文字絕不拼進 `/DA` 或內容串流；名稱、提示與選項皆經 `clean_field_text`／`clean_display_text` 後寫為 PDF 字串物件。app 一律不寫 `/A`、`/AA`、`/JS`、`/JavaScript`、`/CO`、`/XFA`、`/NeedAppearances`、`/RV`、`/DS`，也不寫簽名欄的 `/V`、`/Lock`、`/SV`。

### 外觀、`/Tabs` 與 `/AcroForm` 決定

1. **空白簽名欄只畫邊框**：照 `/MK` 的 `/BC`、`/BG` 與 `/BS` 的 `/W`、`/S`（虛線加 `/D`）由 worker 直接寫出 Form XObject `/AP /N`，兩樣都沒設時串流為空、不附任何字型資源；改屬性與移動時重畫；拿掉 MuPDF 預設的 `/Lock` 且不寫 `/SV`、`/V`、`/DA`。修改其他欄位、存檔、扁平化之後都不會變回 MuPDF 的箭頭。
2. **`/Tabs`**：頁面沒有 `/Tabs` 就不寫；原本是 `/R` 或 `/C` 時，改了該頁 Tab 順序就拿掉 `/Tabs`（不寫 PDF 2.0 的 `/A` 或 `/W`）；`/S` 原樣保留。
3. **ZapfDingbats 不帶 `/Encoding`**：建立、更新或移動核取方塊與選項按鈕並產生外觀後，以既有安全 Rust（`PdfObject`）移除外觀資源與 `/AcroForm /DR /Font` 裡 `/BaseFont /ZapfDingbats` 字型字典的 `/Encoding`（避免部分閱讀器將核取記號顯示為缺字框），無需新的 `unsafe` 或修改 fork。
4. **`/AcroForm`**：文件沒有 `/AcroForm` 時建成**間接物件**並補上 `/Fields`、`/DR`（Base-14 字型）與 `/DA`；原本已有的，缺 `/DR` 或 `/DA` 時補上。
5. **文字／選單外觀共用 #865 管線**：`AddField`、`UpdateField`、`MoveField` 重畫文字、下拉選單與清單方塊時先標記 widget 為已變更，再走共用的 `update_text_or_choice_appearance`（暫時 `/Lang (zh-Hant)`、中英半形空白與清單選取底色）。

### 編輯模式畫面、屬性面板與「Tab 順序」面板

- **進入與離開**：「⋯」→「編輯表單欄位」（及命令面板 `editFormFields`）。沒有文件、作者禁止修改或加註解（`modify` 與 `annotate`）、有數位簽章、或已知有 XFA 時停用並說明原因；沒有表單的文件仍可進入。進入前先透過 `FieldEdits.whenSettled` 送出正在輸入的欄位值；若 worker 查詢時回傳 `Xfa`（前端尚未得知），退出模式並跳出對話框說明先以「分享前淨化…」建立副本再編輯。
- **頁面互動**（`PageEditableFields`）：編輯模式中取代可填寫的 `PageFields`，顯示所有可編輯欄位（含隱藏欄位與空白簽名欄）。點選欄位為選取而非填寫；選取欄位種類後在頁面上拖曳畫出範圍，或以鍵盤按「在目前頁中央新增」（或在放置覆蓋層按 `Enter`）置於目前頁可見區域中央；選取後可拖曳本體移動、拖曳八個控制點縮放，或以方向鍵移動 1 點（加 `Shift` 10 點）、`Ctrl`＋方向鍵縮放 1 點（加 `Shift` 10 點）、`Delete`／`Backspace` 刪除；`Esc` 先取消放置或選取，再按一次離開編輯模式並恢復填寫。所有座標轉換支援縮放與 0°／90°／180°／270° 旋轉；結構編輯經由 `FieldEdits` 佇列以最新 `DocumentId` 循序送出；復原／重做或刪除導致選取的欄位消失時自動取消選取。
- **屬性面板**（`FieldPropertiesPanel`）：右側面板分「屬性」與「Tab 順序」兩分頁。依 ADR 0030 只顯示該種類具備的屬性，區分「整個欄位（欄位層級）」與「只有這一個（元件層級）」（多元件欄位另顯示影響數量提醒）；只送出實際修改的屬性（未動的「其他（不變）」值不放入 patch）；提示文字為空時提醒、`hasScript` 時顯示腳本不執行與改名風險提醒；名稱重複、含 `.`、超限或 worker 拒絕時就地顯示原因並保留使用者的輸入；選項按鈕提供「加一個按鈕到這個群組」，下拉選單與清單方塊可新增、刪除與調整選項順序。
- **「Tab 順序」面板**（`TabOrderPanel`）：列出目前頁面的欄位與 1 起始編號（頁面上同步標示號碼），支援點擊或鍵盤選取、上移／下移按鈕與 `Alt+↑`／`Alt+↓` 調整順序，以及「依位置排序」（由上而下、由左而右）送出 `SetTabOrder`。
- **不做**：欄位格式／驗證／計算、表單腳本（#238）、簽進空白簽名欄（#902）與更新 tagged PDF 結構樹（列於使用手冊已知限制）。

### 偵測欄位（B9-09，#929）

編輯模式的「偵測欄位」看**目前這一頁**的線條、方框與文字，建議可以放欄位的位置；不連網、不用 AI、不做 OCR。使用者取消勾選不要的，按「加入」才寫入，「取消」什麼都不改。

- **唯讀查詢**：`detect_form_fields` → `DetectFormFields` → `PdfDocument::detect_form_fields`（`crates/pdf_worker/src/engine/form_detection.rs`）。條件和 `page_field_properties` 相同：作者不允許、已簽章、XFA、表單結構有誤時回 `Unusable` 與原因。
- **收集**：自訂的 MuPDF device 走過頁面內容（不含註解與欄位），只留下水平與垂直的細線（描邊，或厚度 3 點以內的填滿矩形）和「占位置的東西」（圖片、深色區塊、曲線與斜線）。近白色或幾乎透明的不算，淺色底色不算占位置；文字來自 MuPDF 的文字頁，連續四個以上的底線字元當成一條線。
- **判斷**（`form_detection/geometry.rs`，純幾何、不碰 MuPDF）：
  1. 四條線圍成的最小空白方框或表格儲存格（寬 24 點、高 10 點以上，不超過頁面的一半）→ 文字欄位；表格左上角的空白格（右邊與下面那格都有字）除外；
  2. 6～20 點、不屬於表格的空白正方形 → 核取方塊；
  3. 左邊同一行有標籤的線；線上方有以冒號結尾的標籤；或至少兩列、每列只有一個短標籤而且中間沒有其他文字的列底線 → 文字欄位。冒號後面已經有以數字開頭的字（前面可以有正負號或貨幣符號，「Subtotal: 10.00」）就是填好了，不建議；單位（「cm」「m²」）、斜線後面（「/ 100」）與括號裡（「(max. 50 words)」）的數字不算。
  
  已有欄位、已有文字或圖案、和另一個建議重疊的地方都不建議。寧可少建議：連續單格（身分證字號格子）、標籤在線的下方、圓角大於約 2 點的框、`□` 字元都不處理。
- **已知限制**（規則會變得很脆弱，所以不處理，由使用者取消勾選或自己加欄位）：
  - 多建議：以冒號結尾的標題加橫線（「Summary:」）；連續幾個短標題各有底線、中間沒有內文；有格線的圖表；標籤後面已填、但沒有以數字開頭的字的答案（例如「民國90年」）。
  - 少建議：沒有框線的灰底輸入框、點線、以深色填滿再蓋白色畫出的框、`/UserUnit` 很大的頁面；「Date: __/__/__」只建議最後一段；沒有冒號的底線列之間有說明文字（標籤下方的第二行小字）時整組不建議；標題列在右、列名在下的格線，左上的空白格不建議。
  - 名稱：隱形或裁切掉的文字也會成為名稱；數字表格的空白格用左邊那格的數字；清不掉的看不見字元見 #957。
- **名稱**：旁邊的標籤去掉前後符號、`.` 換成空白、最多 40 個字，重複時加 `_2`、`_3`；沒有可用的字時用 `Text1`、`Check1`（ADR 0030）。提示文字是整個標籤。標籤來自不可信的文件，經 `clean_display_text` 清掉控制與看不見的格式字元。
- **上限**（`limits.rs`）：路徑線段 20,000、線與圖形 4,000、文字段 4,000、比對次數 4,000 萬、建議 200；超過任何一項就回 `TooComplex`（「這一頁太複雜」），不回一部分結果。
- **加入是一個編輯**：`Edit::AddFields`（1～200 個欄位，只收文字欄位與核取方塊，必須有名稱，不收預設值），所以一次復原就全部拿掉，復原紀錄與崩潰復原日誌的格式都不變。worker 先檢查全部欄位（規則同 `AddField`，加上批次內重複名稱與每頁總數），再在同一份載入的頁面上逐一建立（規則與 `add_field` 是同一段程式），最後一次產生全部外觀、重讀表單確認。頁面、名稱與外觀都只走一次，因為 MuPDF 每次更新外觀都會走過該頁全部註解，逐一加入的時間會和頁面上既有的數量相乘。
- **全部或都不加**：開始變更之後的任何錯誤都回 `EditNotVerified`（主行程看到 `Internal`），主行程就丟掉 worker 裡改到一半的文件，用原始位元組與先前的編輯重新開啟；和其他編輯失敗時相同。
- **畫面**（`fieldDetection.ts`、`DetectedFields.tsx`）：頁面上的框線與右側清單是同一份選擇；`Esc` 先關掉建議；文件一有變更或離開表單編輯模式就丟掉建議，也不再顯示晚到的「沒有偵測到」；關閉後焦點回到「偵測欄位」按鈕；加入途中框線與清單都不能改。加入的欄位沒有框線與背景（頁面本身已經畫了），高 40 點以上的方框設為多行。

### 一個值接著一個值、存檔與關閉

每個編輯都給文件新的 `DocumentId`，而頁面在主行程送出新狀態之後的一瞬間才會重新繪製。使用者離開一個欄位、立刻進入下一個時，兩個值不能都用頁面還顯示的舊代號送出；欄位的值是在「離開欄位」這個隱含動作時才送出的，所以按下 `Ctrl+S` 或關閉分頁時，可能還有一個值沒送出、或正在路上。做法：

- `useTabs.latestInfo(tab)`：每個分頁的文件，以主行程最後說的為準（開啟事件的監聽函式同步更新，不等畫面繪製）；
- `FieldEdits`（`edits.ts`）：欄位的編輯排成一列，一個被回覆了才送下一個，每個用當時的 `latestInfo` 的代號；失敗的不擋後面的。編輯被回覆之後還要等到 `latestInfo` 的代號換了才算完成：新文件是在開啟事件頻道上宣布的，主行程先送出事件再回覆命令，但 Tauri 的頻道傳大訊息（約 8 KB 以上，也就是兩百頁左右的文件）時，是另外抓取內容，可能比回覆晚到；等待最久 3 秒，免得遺失的事件擋住以後的編輯。所有分頁共用一個（`App`），所以關閉分頁也等得到；
- `FieldEdits.whenSettled(next)`：先讓正在輸入的欄位失焦（把輸入的值送出；頁面已經捲走的欄位在移除時就排進來了），等排隊的編輯都被回覆，才呼叫 `next`；沒有欄位在編輯時立刻呼叫，其他指令的行為與以前一樣。儲存、另存新檔與關閉分頁都經過它，之後用 `latestInfo` 的文件代號與「有未儲存的變更」狀態。儲存與另存新檔之後，焦點回到使用者原本在輸入的欄位（使用者可能接著輸入；這段時間裡自己移到別處的不搶回）；關閉分頁不用；
- **關閉視窗**（標題列的 ✕，[#153](https://github.com/winner0988/Pdf-reader/issues/153)）：主行程只知道已經套用的編輯，所以關閉視窗時一律先問頁面（沒有未儲存的分頁時 `closeRequested` 的 `tabs` 是空的）；頁面經過 `whenSettled` 把正在輸入的值送出，再呼叫 `close_window(false)`。主行程若這時有了未儲存的分頁，就不關閉，改送出帶著分頁的 `closeRequested`，由頁面詢問「儲存／不儲存／取消」；沒有就關閉。頁面完全沒有回應時（例如 WebView 當掉），沒有未儲存的分頁的視窗在 5 秒後關閉。

## 測試

- worker（`crates/pdf_worker/src/engine.rs`，語料 `benign/form-fields.pdf`，由 `tests/corpus/generate.py` 產生）：
  - 列出欄位：種類、位置、值、選項、旗標、提示文字與名稱、群組的每個按鈕；
  - 填寫文字（含中文與多行）、核取方塊、選項按鈕（整組一起變）、下拉選單、清單方塊，存檔、重新開啟後值都在（密碼欄位除外）；按鈕的值是名稱；核取方塊可以關掉，欄位可以清空；
  - 不能有的值一律拒絕、什麼都不改變：唯讀欄位、密碼欄位（直接或繼承 `/Ff` 第 14 位元，以不壓縮存檔確認找不到輸入的值、去掉 trailer `/ID` 後存檔位元組不變，且檔案裡原有的值不受 `set_field_value` 或 `reset_form` 影響）、太長、單行欄位有換行、不是選項、核取方塊的其他值、選項按鈕關掉、不在那一頁或不存在的欄位；
  - 腳本：`malicious/field-aa.pdf` 的欄位 `hasScript` 為真，填寫後值改了，腳本沒有執行；沒有腳本的樣本都是假；
  - 表單腳本（`tests/form_scripts.rs`，語料 `form-calculation.pdf`、`form-calculation-total-only.pdf`、`malicious/form-script-runaway.pdf`）：啟用前不執行；計算與格式；拒絕、例外、太多改變、逾時之後文件不變（比對去掉 `/ID` 的存檔位元組）；只執行四種事件；上限；清理；同一欄位的多個 widget；加密文件；
  - 扁平化：沒有欄位、檔案中沒有 `AcroForm`、`/FT`、`/Widget`，填的值在頁面文字中；有簽章的文件拒絕；
  - 清除表單：各種欄位（含單行／多行文字、核取方塊、選項按鈕整組、下拉選單、清單方塊）、有／無 `/DV`、繼承的 `/DV`（含超過 `MAX_FIELD_DEPTH` 截斷）、不合法 `/DV` 被共同檢查拒絕並清空、唯讀與隱藏欄位不動、多頁、有簽章文件不拒絕、選項按鈕 `SetFieldValue` 仍拒絕 `Off`，以及 worker 整合測試（存檔後重新開啟、通過 `qpdf --check` 與 `Revert` 復原）；
  - 填寫外觀（`crates/pdf_worker/src/engine/forms.rs` 與 `tests/saving.rs`，#865）：未設 `/Lang` 時改用 `UniCNS-UTF16-H`（不改 `/Catalog /Lang` 且移除暫時 `/Lang`）、保留既有文件與欄位 `/Lang`（如 `ja`、`zh-CN`）、中文字後空白改用拉丁字型並維持對齊／自動字級／換行一致、清單方塊依 `/TI` 與字級畫出選取底色（清空或捲出時不畫）、下拉選單／多行／comb 欄位與扁平化正常，以及 `qpdf --check`；
  - 權限位元（含修訂版 2 的例外）。
  - 負向對照：選項按鈕只改自己的 widget，測試失敗；`/DV` 不經檢查直接設、不跳過唯讀、拿掉主行程權限檢查或拿掉 worker 的密碼欄位檢查時各對應測試失敗；拿掉語言預設、空白改寫或清單底色時，對應的外觀測試失敗。
- 主行程的表單腳本（`documents.rs`）：輸入與總計是一個編輯、一次復原；以會計數的腳本確認復原、重做、worker 重啟、崩潰復原都不執行腳本（腳本啟用中也一樣）；逾時後文件不變、腳本關閉（含有密碼的文件）；頁面送 `setFieldValues` 被拒絕；日誌裡不合法或不認得的編輯。
- 主行程（`src-tauri/src/documents.rs`）：填寫、清除表單、復原、重做（編號不變）、存檔後的值、扁平化與它的復原；不是文字的值、不存在的頁與欄位、唯讀欄位、密碼欄位、單行有換行都被拒絕且不算編輯；作者不允許時（RC4 語料）拒絕；建立與修改表單欄位（#687）的 `modify` + `annotate` 權限檢查（含擁有者密碼全部允許）、合約拒絕不變、復原／重做／worker 重啟／崩潰復原重播後物件編號與屬性不變。
- 建立與修改欄位（`crates/pdf_worker/tests/form_field_edits.rs`，#687）：六種欄位建立、存檔、重開、填寫、扁平化與 `qpdf --check`；唯讀查詢 `page_field_properties` 逐項比對六種欄位的全部屬性、既有表單、隱藏欄位、空白簽名欄、CMYK／非 Base-14 字型等「其他」值、已簽章／XFA／四個壞表單語料與查詢前後去 `/ID` 存檔位元組一致；每個寫出檔案走訪全部物件驗證不含禁用鍵且每個 widget 皆有 `/AP /N`；四個決定（空白簽名欄邊框外觀與存活、`/Tabs` 規則、ZapfDingbats 去 `/Encoding`、間接 `/AcroForm` 補 `/DR`/`/DA`）；多 widget 欄位分層更新與刪除最後一個才刪欄位；既有 `/AA` 與其他屬性保留、刪除時清理 `/CO`；各種不合法編輯／已簽章／XFA 拒絕且去掉 trailer `/ID` 後位元組不變；四個壞掉的表單結構語料（由 `tests/corpus/generate.py` 產生）與 `fuzz/fuzz_targets/edit_document.rs`、`fuzz/fuzz_targets/read_document.rs`。
- 偵測欄位（#929）：幾何規則、每項上限與隨機頁面的單元測試（`form_detection/geometry.rs`）；名稱、惡意標籤與加到一半失敗（`form_detection.rs`）；語料 `benign/form-detection.pdf`、`malformed/form-detection-grid.pdf` 的預期結果、加入、存檔、重開與 `qpdf --check`（`crates/pdf_worker/tests/form_detection.rs`）；一次復原、重做、崩潰復原後編號不變、加到一半失敗後文件不變（`src-tauri/src/documents.rs`）；畫面（`fieldDetection.test.tsx`）與 E2E（`forms.spec.ts`）。
- 合約（`crates/ipc_contract`）：編輯與 worker 回傳的欄位的驗證、欄位文字的清理、五種表單欄位編輯的驗證與 JSON／postcard 往返。
- 前端（`src/features/forms/`）：
  - `Forms.test.tsx`：欄位的種類、順序與名稱、位置；各種欄位送出的編輯；失敗時回復；焦點在新欄位清單到來後不變；密碼欄位不呼叫 `setFieldValue`、顯示不存檔提示、「清除表單」清掉密碼輸入框；腳本提示；沒有權限時只能看；清單方塊的單鍵；扁平化與清除表單的選單、對話框、取消、失敗、空表單與權限；一個值接著一個值（用主行程最新的代號、等前一個被回覆、失敗後繼續）；輸入到一半按 `Ctrl+S`、`Ctrl+Shift+S` 先送出再存檔；輸入到一半把頁面捲走或換頁（#996）：只送一次、捲回來還在、接著存檔會包含，送不出去時說明，按過 `Esc`、改回原值與密碼欄位都不送；
  - `FormEdit.test.tsx`：表單編輯模式所有停用原因與 XFA 對話框、無表單文件進入、進入前先送出輸入中的值、拖曳與純鍵盤建立／移動／縮放／刪除與兩段 `Esc`、旋轉頁面座標換算、只送有改的屬性與保留「其他（不變）」、驗證或失敗時保留輸入、Tab 順序上下移動與依位置排序、欄位消失時取消選取；
  - `formScripts.test.ts`、`FormScriptsConsent.test.tsx`：什麼時候提示（各種欄位的第一次改變、只點到不提示、只有格式腳本的表單）；提示列不搶焦點、不丟字；保持停用後從狀態列啟用、重算、再停用；啟用時正在送出的值不遺失也不重複；停止、太大、拒絕、改變太多；重新輸入密碼；復原；
  - `edits.test.ts`：`FieldEdits` 的排隊與 `whenSettled`；
  - `closing.test.tsx`：輸入到一半關閉分頁（`Ctrl+W`、滑鼠）或視窗會先送出，並詢問是否儲存；頁面已經捲走時也一樣（#996）。
- E2E（`tests/e2e/forms.spec.ts`）：填完樣本表單的每一種欄位後另存新檔，重新開啟的值都在；填密碼欄位後另存新檔，重新開啟後欄位為空；輸入到一半把頁面捲走再存檔，重新開啟後值還在（#996）；有腳本的欄位可以填，提示列出現，保持停用時腳本不執行，啟用後也不顯示腳本要求的對話框；計算的表單先保持停用、填完再啟用，總計正確；扁平化後另存，新檔沒有欄位、頁面上的值搜尋得到；建立六種表單欄位（含選項按鈕加入同群組與下拉／清單選項）、修改屬性、另存新檔、重新開啟、填寫並扁平化；只用鍵盤從命令面板進入編輯模式建立欄位並填寫。
