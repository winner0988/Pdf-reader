//! POC 1 for Issue #445 (ADR 0035): generates three PDFs with a parent note and a reply
//! (`Text` annotation with `/IRT`, without `/RT`, at the same `/Rect`, without `/M`,
//! `/CreationDate`, or `/NM`) for manual inspection in Acrobat Reader and Edge/Firefox:
//!
//! - `reply-no-popup.pdf`: reply has no `Popup` annotation.
//! - `reply-with-popup.pdf`: reply keeps the `Popup` annotation MuPDF creates.
//! - `reply-with-author.pdf`: same as `reply-no-popup.pdf`, with `/T` set on both notes.
//! - `README-POC.txt`: Traditional Chinese verification checklist for the owner.

use std::path::{Path, PathBuf};

use mupdf::Rect;
use mupdf::pdf::{PdfDocument as MuPdfDocument, PdfWriteOptions};

const NOTE_RECT: Rect = Rect {
    x0: 100.0,
    y0: 100.0,
    x1: 120.0,
    y1: 120.0,
};

fn corpus_single_page() -> Vec<u8> {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus/benign/single-page.pdf");
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn add_note_and_reply(
    keep_reply_popup: bool,
    author: Option<&str>,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let doc = MuPdfDocument::from_bytes(&corpus_single_page())?;
    let mut page = doc.load_pdf_page(0)?;

    let parent_xref = {
        let mut parent =
            page.add_text_annotation(NOTE_RECT, "這是原本的附註（測試回覆串的父註解）。")?;
        if let Some(name) = author {
            parent.set_author(name)?;
        }
        parent.update()?;
        parent.xref()?
    };

    let mut reply = page.add_text_annotation(
        NOTE_RECT,
        if keep_reply_popup {
            "這是回覆的內容（保留 MuPDF 產生的 Popup）。"
        } else {
            "這是回覆的內容（沒有 Popup）。"
        },
    )?;
    if let Some(name) = author {
        reply.set_author(name)?;
    }
    reply.update()?;

    let parent_ref = doc.new_indirect(parent_xref, 0)?;
    reply.object().dict_put("IRT", parent_ref)?;

    let popup_xref = if !keep_reply_popup {
        let popup_xref = reply
            .object()
            .get_dict("Popup")?
            .and_then(|obj| obj.as_indirect().ok());
        reply.object().dict_delete("Popup")?;
        popup_xref
    } else {
        None
    };
    drop(reply);

    if let Some(popup_xref) = popup_xref
        && let Some(mut annots) = page.object().get_dict("Annots")?
    {
        for index in (0..annots.len()?).rev() {
            let i = i32::try_from(index)?;
            if annots.get_array(i)?.and_then(|obj| obj.as_indirect().ok()) == Some(popup_xref) {
                annots.array_delete(i)?;
            }
        }
    }

    let mut options = PdfWriteOptions::default();
    options.set_garbage(true);
    let mut out = Vec::new();
    doc.write_to_with_options(&mut out, options)?;
    Ok(out)
}

fn readme_text() -> &'static str {
    "\
Issue #445（ADR 0035）POC 1 手動相容性驗證說明
================================================

這個資料夾由 `cargo run -p pdf_worker --example replies_poc` 從
`tests/corpus/benign/single-page.pdf` 產生，用來確認本專案寫出的回覆註解
在其他 PDF 閱讀器中的顯示是否符合預期。

一、檔案說明
1. reply-no-popup.pdf
   - 第 1 頁有一個父附註（Text）與一則回覆（Text）。
   - 回覆的特徵：有 `/IRT` 指向父附註、沒有 `/RT`（預設即回覆）、位置與父附註
     完全相同、沒有時間（`/M`、`/CreationDate`）、沒有 `/NM`、沒有 `/T`，
     且刪除了 MuPDF 預設加上去的 `Popup` 彈出視窗。

2. reply-with-popup.pdf
   - 與 `reply-no-popup.pdf` 相同，差別只在於回覆保留了 MuPDF 加上去的
     `Popup` 彈出視窗。

3. reply-with-author.pdf
   - 與 `reply-no-popup.pdf` 相同，差別在於父附註與回覆都透過
     `set_author` 寫入了 `/T`（顯示名稱：`測試者`）。

二、請開啟的工具與檢查項目
請分別用 **Adobe Acrobat Reader** 與另一個閱讀器（**Microsoft Edge** 或
**Mozilla Firefox**）開啟上面三個檔案，檢查以下項目：

1. 回覆串顯示：
   - 打開 `reply-no-popup.pdf` 與 `reply-with-popup.pdf`：
     回覆是否顯示在父附註底下的「同一串」中，而不是被列成兩個獨立的附註？
2. 頁面上有沒有多出圖示或異常彈窗：
   - 比較 `reply-no-popup.pdf` 與 `reply-with-popup.pdf`：
     在頁面上是否只看到一個附註圖示（沒有多出第二個圖示或錯位的彈出視窗）？
   - 點開父附註或回覆時，兩個檔案在 Acrobat Reader 與 Edge／Firefox 的彈窗
     行為是否都正常（`reply-no-popup.pdf` 不會因為沒有 `/Popup` 而打不開，
     `reply-with-popup.pdf` 也不會多出一個空彈窗或第二個圖示）？
3. 作者名稱顯示：
   - 打開 `reply-with-author.pdf`：
     父附註與回覆是否都正確顯示作者「測試者」（無亂碼）？
   - 打開 `reply-no-popup.pdf` 與 `reply-with-popup.pdf`：
     是否未顯示任何本機帳號或可識別使用者的名稱？

三、回報方式
請將 Acrobat Reader 與 Edge／Firefox 對這三個檔案的觀察結果直接留言貼回
GitHub Issue #445（註明閱讀器名稱與版本、三個檔案的顯示結果，以及正式實作
時回覆應不加 `/Popup` 或保留 `/Popup`）。
"
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("poc-445"));
    std::fs::create_dir_all(&out_dir)?;

    let files = [
        ("reply-no-popup.pdf", add_note_and_reply(false, None)?),
        ("reply-with-popup.pdf", add_note_and_reply(true, None)?),
        (
            "reply-with-author.pdf",
            add_note_and_reply(false, Some("測試者"))?,
        ),
    ];

    for (name, bytes) in files {
        let dest = out_dir.join(name);
        std::fs::write(&dest, bytes)?;
        println!("wrote {}", dest.display());
    }

    let readme = out_dir.join("README-POC.txt");
    std::fs::write(&readme, readme_text().as_bytes())?;
    println!("wrote {}", readme.display());
    Ok(())
}
