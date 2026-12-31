//! Every node of a text page must be aligned for its type (#882): the iterators of the `mupdf`
//! crate make references of the nodes, and a debug build stops the program at a reference that
//! is not aligned. MuPDF puts the name of a structure behind the node that has it, so whatever
//! it allocates next shows an alignment of 4, which is what MuPDF chooses for itself where GCC
//! or Clang build it for x86-64.

use mupdf::text_page::TextBlockType;
use mupdf::{Document, TextPageFlags};

/// A page with a tagged text for each of `names`.
fn tagged_page(names: &[&str]) -> Vec<u8> {
    let mut content = String::from("BT /F1 12 Tf 72 720 Td 40 TL\n");
    for (id, name) in names.iter().enumerate() {
        content += &format!("/{name} << /MCID {id} >> BDC (text) Tj EMC T*\n");
    }
    content += "ET\n";
    let (mut kids, mut tree) = (String::new(), Vec::new());
    for (id, name) in names.iter().enumerate() {
        kids += &format!("{} 0 R ", 8 + id);
        tree.push(format!(
            "<< /Type /StructElem /S /{name} /P 6 0 R /Pg 3 0 R /K {id} >>"
        ));
    }
    let mut objects =
        vec![
        "<< /Type /Catalog /Pages 2 0 R /MarkInfo << /Marked true >> /StructTreeRoot 6 0 R >>"
            .to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /StructParents 0 /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_owned(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
        format!("<< /Type /StructTreeRoot /K [{kids}] /ParentTree 7 0 R >>"),
        format!("<< /Nums [0 [{kids}]] >>"),
    ];
    objects.append(&mut tree);

    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut xref = format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
    for (index, object) in objects.iter().enumerate() {
        xref += &format!("{:010} 00000 n \n", pdf.len());
        pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let start = pdf.len();
    let size = objects.len() + 1;
    pdf.extend(xref.bytes());
    pdf.extend(
        format!("trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF\n").bytes(),
    );
    pdf
}

#[test]
fn every_node_of_a_text_page_is_aligned() {
    // One name after the other, of every length that matters to an alignment of 8.
    let names = [
        "P", "H1", "Div", "Sect", "Aside", "Figure", "Caption", "Document",
    ];
    for count in 1..=names.len() {
        let pdf = tagged_page(&names[names.len() - count..]);
        let document = Document::from_bytes(&pdf, "application/pdf").unwrap();
        let page = document.load_page(0).unwrap();
        let text = page.to_text_page(TextPageFlags::COLLECT_STRUCTURE).unwrap();
        // The block of a structure is allocated after the name of the one before it.
        let structs = text
            .blocks()
            .filter(|block| block.r#type() == TextBlockType::Struct)
            .count();
        assert_eq!(structs, count);
    }
}
