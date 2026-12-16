//! Scanned page decoding, metadata stripping, A4 DPI sizing, and multi-page PDF assembly
//! through the real `pdf_worker` in the real AppContainer sandbox (B7-07, #689, ADR 0031).
#![cfg(windows)]

mod common;

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use ipc_contract::limits::{
    MAX_SCAN_PAGE_BYTES, MAX_SCAN_THUMBNAIL_PNG_BYTES, MAX_SCAN_THUMBNAIL_SIDE_PX,
};
use ipc_contract::types::{ErrorCode, Rotation};
use ipc_contract::worker::{WorkerRequest, WorkerResponse};
use worker_host::{HostConfig, WorkerHost};

fn host() -> WorkerHost {
    WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig::default(),
    )
}

fn corpus(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name)
}

fn read_corpus(name: &str) -> Vec<u8> {
    let path = corpus(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn temp_path(name: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    std::env::temp_dir().join(format!(
        "pdf-worker-{}-scan-{}-{name}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn assert_near(actual: f32, expected: f32, tolerance: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{label}: expected {expected} +/- {tolerance}, got {actual}"
    );
}

fn assert_clean_pdf(bytes: &[u8], label: &str) {
    for forbidden in [
        b"/Info".as_slice(),
        b"/Producer".as_slice(),
        b"/Creator".as_slice(),
        b"Canon".as_slice(),
        b"EOS 5D".as_slice(),
        b"2023:07:04".as_slice(),
        b"Jane Q.".as_slice(),
        b"ScanDriver".as_slice(),
    ] {
        assert!(
            !contains(bytes, forbidden),
            "{label}: output PDF must not contain {:?}",
            String::from_utf8_lossy(forbidden)
        );
    }
}

fn assert_valid_png(png: &[u8], width: u32, height: u32, label: &str) {
    assert!(
        png.starts_with(b"\x89PNG\r\n\x1a\n"),
        "{label}: thumbnail must be PNG"
    );
    assert!(
        png.len() <= MAX_SCAN_THUMBNAIL_PNG_BYTES,
        "{label}: thumbnail exceeds cap"
    );
    assert!((1..=MAX_SCAN_THUMBNAIL_SIDE_PX).contains(&width));
    assert!((1..=MAX_SCAN_THUMBNAIL_SIDE_PX).contains(&height));
}

/// Builds a deterministic Windows BMP in memory (1, 8, or 24 bpp) with `dpi` in pixels/meter.
fn build_bmp(width: u32, height: u32, bpp: u16, dpi: u32) -> Vec<u8> {
    let ppm = ((dpi as f64) / 0.0254).round() as u32;
    let stride = (width as usize * bpp as usize).div_ceil(32) * 4;
    let palette_entries: usize = match bpp {
        1 => 2,
        8 => 256,
        24 => 0,
        _ => unreachable!(),
    };
    let palette_bytes = palette_entries * 4;
    let pixel_offset = 14 + 40 + palette_bytes;
    let pixel_bytes = stride * height as usize;
    let file_size = pixel_offset + pixel_bytes;

    let mut out = Vec::with_capacity(file_size);
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&bpp.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&ppm.to_le_bytes());
    out.extend_from_slice(&ppm.to_le_bytes());
    out.extend_from_slice(&(palette_entries as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    // Palette
    match bpp {
        1 => {
            out.extend_from_slice(&[0, 0, 0, 0, 255, 255, 255, 0]);
        }
        8 => {
            for i in 0..=255u8 {
                out.extend_from_slice(&[i, i, i, 0]);
            }
        }
        24 => {}
        _ => unreachable!(),
    }
    // Pixels (uniform off-white so compression is fast)
    let fill = match bpp {
        1 => 0xFFu8,
        8 => 240u8,
        24 => 245u8,
        _ => unreachable!(),
    };
    out.resize(file_size, fill);
    out
}

#[test]
fn corpus_scan_images_produce_right_page_sizes_thumbnails_and_no_metadata() {
    let mut worker = host();

    let cases: [(&str, f32, f32, Rotation); 8] = [
        (
            "images/scan-a4-300dpi-exif.jpg",
            595.2,
            840.96,
            Rotation::None,
        ),
        (
            "images/scan-a4-600dpi-exif.jpg",
            595.2,
            841.92,
            Rotation::Cw90,
        ),
        ("images/scan-a4-300dpi.tif", 595.2, 841.92, Rotation::Cw180),
        ("images/scan-a4-600dpi.tif", 595.32, 841.92, Rotation::Cw270),
        ("images/scan-1bpp-300dpi.bmp", 144.0, 204.0, Rotation::None),
        ("images/scan-8bpp-300dpi.bmp", 96.0, 144.0, Rotation::None),
        ("images/scan-24bpp-300dpi.bmp", 48.0, 144.0, Rotation::None),
        ("images/scan-1bpp-600dpi.bmp", 144.0, 204.0, Rotation::None),
    ];

    let mut prepared_pages: Vec<(Vec<u8>, Rotation)> = Vec::new();

    for (name, exp_w, exp_h, rot) in cases {
        let raw = read_corpus(name);
        let resp = worker
            .scan_add_page(raw, None)
            .unwrap_or_else(|e| panic!("{name}: scan_add_page failed: {e}"));
        let WorkerResponse::ScanPageAdded {
            pdf_bytes,
            width_pt,
            height_pt,
            thumbnail_png,
            thumbnail_width,
            thumbnail_height,
            ..
        } = resp
        else {
            panic!("unexpected response: {resp:?}");
        };
        assert_near(width_pt, exp_w, 1.5, &format!("{name} width"));
        assert_near(height_pt, exp_h, 1.5, &format!("{name} height"));
        assert_valid_png(&thumbnail_png, thumbnail_width, thumbnail_height, name);
        assert_clean_pdf(&pdf_bytes, name);
        prepared_pages.push((pdf_bytes, rot));
    }

    // Assemble all 8 pages via ScanAppendPage + ScanWritePdf
    for (i, (pdf_bytes, rotation)) in prepared_pages.into_iter().enumerate() {
        let resp = worker
            .scan_append_page(i == 0, pdf_bytes, rotation)
            .unwrap_or_else(|e| panic!("append page {i}: {e}"));
        assert!(
            matches!(resp, WorkerResponse::ScanPageAppended { pages, .. } if pages == (i as u32) + 1),
            "unexpected append response: {resp:?}"
        );
    }

    let out_path = temp_path("assembled.pdf");
    let out_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&out_path)
        .expect("create output pdf");
    let written_resp = worker.scan_write_pdf(&out_file).expect("scan_write_pdf");
    drop(out_file);

    let WorkerResponse::ScanPdfWritten { bytes, pages, .. } = written_resp else {
        panic!("unexpected write response: {written_resp:?}");
    };
    assert_eq!(pages, 8);
    let final_bytes = std::fs::read(&out_path).expect("read final pdf");
    assert_eq!(final_bytes.len() as u64, bytes);
    assert_clean_pdf(&final_bytes, "assembled PDF");
    common::check_qpdf(&out_path);

    // Reopen the assembled PDF in a worker to verify page count and rotated dimensions
    let (_doc, opened) = worker.open(&out_path).expect("reopen assembled pdf");
    let WorkerResponse::Opened { document, .. } = opened else {
        panic!("unexpected open response: {opened:?}");
    };
    assert_eq!(document.pages.len(), 8);
    // Page 0: A4 portrait (no rotation)
    assert_near(document.pages[0].width_pt, 595.2, 1.5, "page 0 width");
    assert_near(document.pages[0].height_pt, 841.0, 1.5, "page 0 height");
    // Page 1: A4 rotated 90 deg -> landscape
    assert_near(
        document.pages[1].width_pt,
        841.9,
        1.5,
        "page 1 width (cw90)",
    );
    assert_near(
        document.pages[1].height_pt,
        595.2,
        1.5,
        "page 1 height (cw90)",
    );

    std::fs::remove_file(&out_path).ok();
}

#[test]
fn full_a4_bmp_300_and_600_dpi_in_sandbox_worker() {
    let mut worker = host();

    // Full A4 pixel dimensions at 300 dpi (2480 x 3508) and 600 dpi (4961 x 7016, ~34.8 MP).
    // Note: 24-bpp 600 dpi A4 BMP is ~99.6 MiB (> 64 MiB limit) and is excluded by design.
    let cases: [(&str, u32, u32, u16, u32); 5] = [
        ("A4 300 dpi 1-bpp BMP", 2480, 3508, 1, 300),
        ("A4 300 dpi 8-bpp BMP", 2480, 3508, 8, 300),
        ("A4 300 dpi 24-bpp BMP", 2480, 3508, 24, 300),
        ("A4 600 dpi 1-bpp BMP", 4961, 7016, 1, 600),
        ("A4 600 dpi 8-bpp BMP", 4961, 7016, 8, 600),
    ];

    for (label, w, h, bpp, dpi) in cases {
        let bmp = build_bmp(w, h, bpp, dpi);
        assert!(
            bmp.len() <= MAX_SCAN_PAGE_BYTES,
            "{label} should fit within 64 MiB"
        );
        let resp = worker
            .scan_add_page(bmp, Some((dpi, dpi)))
            .unwrap_or_else(|e| panic!("{label} failed: {e}"));
        let WorkerResponse::ScanPageAdded {
            pdf_bytes,
            width_pt,
            height_pt,
            thumbnail_png,
            thumbnail_width,
            thumbnail_height,
            ..
        } = resp
        else {
            panic!("unexpected response: {resp:?}");
        };
        assert_near(width_pt, 595.28, 0.5, &format!("{label} width"));
        assert_near(height_pt, 841.89, 0.5, &format!("{label} height"));
        assert_valid_png(&thumbnail_png, thumbnail_width, thumbnail_height, label);
        assert_clean_pdf(&pdf_bytes, label);
    }

    // Also verify header-derived DPI (None override) on A4 300 dpi BMP stays within BMP's
    // integer pixels/meter rounding (~11811 px/m -> 299 dpi -> 597.19 x 844.74 pt).
    let resp = worker
        .scan_add_page(build_bmp(2480, 3508, 1, 300), None)
        .expect("A4 300 dpi 1-bpp BMP header DPI");
    let WorkerResponse::ScanPageAdded {
        width_pt,
        height_pt,
        ..
    } = resp
    else {
        panic!("unexpected response: {resp:?}");
    };
    assert_near(width_pt, 595.28, 3.0, "header-DPI A4 width");
    assert_near(height_pt, 841.89, 3.5, "header-DPI A4 height");
}

#[test]
fn corrupt_and_oversized_images_fail_and_worker_keeps_serving() {
    let mut worker = host();

    // 1. Corrupt truncated JPEG
    let corrupt = read_corpus("images/scan-corrupt.jpg");
    let err = worker
        .scan_add_page(corrupt, None)
        .expect_err("corrupt JPEG must fail");
    assert_eq!(err.code(), ErrorCode::Corrupted);

    // 2. Huge dimensions PNG (60000 x 60000) -> rejected before pixel decoding
    let huge = read_corpus("images/stamp-huge-dimensions.png");
    let err = worker
        .scan_add_page(huge, None)
        .expect_err("60000x60000 PNG must fail");
    assert_eq!(err.code(), ErrorCode::LimitExceeded);

    // 3. Empty bytes
    let err = worker
        .scan_add_page(Vec::new(), None)
        .expect_err("empty image must fail");
    assert!(matches!(
        err.code(),
        ErrorCode::Corrupted | ErrorCode::InvalidArgument
    ));

    // 4. Oversized payload (> 64 MiB)
    let too_big = vec![0u8; MAX_SCAN_PAGE_BYTES + 1];
    let err = worker
        .scan_add_page(too_big, None)
        .expect_err("payload > 64 MiB must fail");
    assert_eq!(err.code(), ErrorCode::LimitExceeded);

    // 5. Same worker continues serving a valid scanned A4 page cleanly!
    let valid = read_corpus("images/scan-a4-300dpi-exif.jpg");
    let resp = worker
        .scan_add_page(valid, None)
        .expect("worker must keep serving after errors");
    let WorkerResponse::ScanPageAdded {
        width_pt,
        height_pt,
        ..
    } = resp
    else {
        panic!("unexpected response: {resp:?}");
    };
    assert_near(width_pt, 595.2, 1.5, "recovery page width");
    assert_near(height_pt, 841.0, 1.5, "recovery page height");

    // 6. Calling ScanWritePdf with zero appended pages fails cleanly
    let empty_out = temp_path("empty.pdf");
    let out_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&empty_out)
        .expect("create empty output");
    let err = worker
        .scan_write_pdf(&out_file)
        .expect_err("writing 0 pages must fail");
    drop(out_file);
    std::fs::remove_file(&empty_out).ok();
    assert_eq!(err.code(), ErrorCode::InvalidArgument);

    // Verify worker still responds to ping/request
    let resp = worker
        .request(|request| WorkerRequest::ScanAddPage {
            request,
            bytes: read_corpus("images/scan-1bpp-300dpi.bmp"),
            dpi: Some((300, 300)),
        })
        .expect("worker still alive after empty write error");
    assert!(matches!(resp, WorkerResponse::ScanPageAdded { .. }));
}

#[test]
fn scan_build_source_produces_clean_in_memory_pdf_and_rejects_empty_assembly() {
    let mut worker = host();

    // Calling ScanBuildSource before ScanAppendPage fails cleanly and leaves the worker alive.
    let err = worker
        .scan_build_source()
        .expect_err("building source with 0 pages must fail");
    assert_eq!(err.code(), ErrorCode::InvalidArgument);

    let first = worker
        .scan_add_page(read_corpus("images/scan-a4-300dpi-exif.jpg"), None)
        .expect("scan_add_page 1");
    let WorkerResponse::ScanPageAdded {
        pdf_bytes: page1, ..
    } = first
    else {
        panic!("unexpected response: {first:?}");
    };

    let second = worker
        .scan_add_page(read_corpus("images/scan-1bpp-300dpi.bmp"), None)
        .expect("scan_add_page 2");
    let WorkerResponse::ScanPageAdded {
        pdf_bytes: page2, ..
    } = second
    else {
        panic!("unexpected response: {second:?}");
    };

    worker
        .scan_append_page(true, page1, Rotation::None)
        .expect("append 1");
    worker
        .scan_append_page(false, page2, Rotation::Cw90)
        .expect("append 2");

    let built = worker.scan_build_source().expect("scan_build_source");
    let WorkerResponse::ScanSourceBuilt { bytes, pages, .. } = built else {
        panic!("unexpected response: {built:?}");
    };
    assert_eq!(pages, 2);
    assert!(bytes.starts_with(b"%PDF-"));
    assert_clean_pdf(&bytes, "in-memory scan source PDF");

    // Write out to verify with qpdf and reopen in the worker.
    let out_path = temp_path("scan-source.pdf");
    std::fs::write(&out_path, &bytes).expect("write source bytes");
    common::check_qpdf(&out_path);
    let (_doc, opened) = worker.open(&out_path).expect("reopen source pdf");
    let WorkerResponse::Opened { document, .. } = opened else {
        panic!("unexpected open response: {opened:?}");
    };
    assert_eq!(document.pages.len(), 2);
    assert_near(document.pages[0].width_pt, 595.2, 1.5, "page 0 width");
    assert_near(document.pages[0].height_pt, 841.0, 1.5, "page 0 height");
    // Page 1 (144x204 pt) rotated 90 deg -> 204x144 pt.
    assert_near(document.pages[1].width_pt, 204.0, 1.5, "page 1 width");
    assert_near(document.pages[1].height_pt, 144.0, 1.5, "page 1 height");
    std::fs::remove_file(&out_path).ok();
}
