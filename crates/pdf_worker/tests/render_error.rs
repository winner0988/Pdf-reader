//! Page render error handling for malformed content (Issue #552), and for tiling patterns that
//! cannot be painted within the render timeout (Issue #550) or take too long (Issue #672).
#![cfg(windows)]

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ipc_contract::types::Rotation;
use ipc_contract::worker::{WorkerErrorCode, WorkerRequest, WorkerResponse};
use worker_host::{HostConfig, HostError, WorkerHost};

fn corpus(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/corpus")
        .join(name)
}

fn host() -> WorkerHost {
    WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig {
            request_timeout: Duration::from_secs(10),
            ..HostConfig::default()
        },
    )
}

#[test]
fn rendering_malformed_predictor_colors_reports_corrupted_and_worker_stays_running() {
    let mut host = host();
    let (doc, opened) = host
        .open(&corpus("malformed/predictor-colors.pdf"))
        .expect("open predictor-colors.pdf");
    match opened {
        WorkerResponse::Opened { document, .. } => {
            assert_eq!(document.pages.len(), 1);
        }
        ref other => panic!("expected Opened, got: {other:?}"),
    }

    let render_res = host.request(|request| WorkerRequest::Render {
        request,
        doc,
        page_index: 0,
        scale: 1.0,
        rotation: Rotation::None,
    });

    match render_res {
        Err(HostError::Worker(ref error)) => {
            assert_eq!(error.code, WorkerErrorCode::Corrupted);
            assert!(
                error.detail.contains("too many color components"),
                "detail should preserve MuPDF message, got: {}",
                error.detail
            );
        }
        Err(ref other) => panic!("expected HostError::Worker(Corrupted), got: {other:?}"),
        Ok(ref response) => panic!("expected render refusal, got success: {response:?}"),
    }

    assert!(
        host.is_running(),
        "the worker must not be terminated by a failed render"
    );

    // The same worker can open a benign document afterwards and render it.
    let (doc2, opened) = host
        .open(&corpus("benign/single-page.pdf"))
        .expect("open benign document on the same worker");
    assert!(matches!(opened, WorkerResponse::Opened { .. }));
    assert!(host.is_running());

    let render_res2 = host.request(|request| WorkerRequest::Render {
        request,
        doc: doc2,
        page_index: 0,
        scale: 1.0,
        rotation: Rotation::None,
    });
    assert!(matches!(render_res2, Ok(WorkerResponse::Rendered { .. })));
    assert!(host.is_running());
}

#[test]
fn render_region_png_jpeg_on_malformed_predictor_colors_report_corrupted() {
    use ipc_contract::types::RasterRegion;

    let mut host = host();
    let (doc, _) = host
        .open(&corpus("malformed/predictor-colors.pdf"))
        .expect("open predictor-colors.pdf");

    // RenderRegion
    let region_res = host.request(|request| WorkerRequest::RenderRegion {
        request,
        doc,
        page_index: 0,
        scale: 1.0,
        rotation: Rotation::None,
        region: RasterRegion {
            x: 0,
            y: 0,
            width: 100,
            height: 100,
        },
        without_annotations: false,
    });
    match region_res {
        Err(HostError::Worker(ref error)) => {
            assert_eq!(error.code, WorkerErrorCode::Corrupted);
        }
        ref other => panic!("expected HostError::Worker(Corrupted), got: {other:?}"),
    }

    // RenderPng
    let png_res = host.request(|request| WorkerRequest::RenderPng {
        request,
        doc,
        page_index: 0,
        scale: 1.0,
    });
    match png_res {
        Err(HostError::Worker(ref error)) => {
            assert_eq!(error.code, WorkerErrorCode::Corrupted);
        }
        ref other => panic!("expected HostError::Worker(Corrupted), got: {other:?}"),
    }

    // RenderJpeg
    let jpeg_res = host.request(|request| WorkerRequest::RenderJpeg {
        request,
        doc,
        page_index: 0,
        scale: 1.0,
    });
    match jpeg_res {
        Err(HostError::Worker(ref error)) => {
            assert_eq!(error.code, WorkerErrorCode::Corrupted);
        }
        ref other => panic!("expected HostError::Worker(Corrupted), got: {other:?}"),
    }

    assert!(host.is_running());
}

/// The fork's build-time limits refuse these patterns before painting (#550): a tile as large as
/// the page repeated every 0.1 point, and a pattern with a blend mode, whose content MuPDF runs
/// once per repeat. Without them each render runs into the host's 10 s timeout.
#[test]
fn tiling_patterns_that_cannot_finish_report_limit_exceeded_at_once() {
    let mut host = host();
    for name in [
        "malformed/tiling-pattern-large-tile.pdf",
        "malformed/tiling-pattern-blend.pdf",
    ] {
        let (doc, _) = host
            .open(&corpus(name))
            .unwrap_or_else(|error| panic!("open {name}: {error:?}"));
        let started = Instant::now();
        let render_res = host.request(|request| WorkerRequest::Render {
            request,
            doc,
            page_index: 0,
            scale: 1.0,
            rotation: Rotation::None,
        });
        match render_res {
            Err(HostError::Worker(ref error)) => {
                assert_eq!(error.code, WorkerErrorCode::LimitExceeded, "{name}");
                assert!(
                    error.detail.contains("tiling pattern"),
                    "{name}: detail should keep MuPDF's message, got: {}",
                    error.detail
                );
            }
            ref other => {
                panic!("{name}: expected HostError::Worker(LimitExceeded), got: {other:?}")
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{name}: refused only after {:?}",
            started.elapsed()
        );
        assert!(
            host.is_running(),
            "{name}: the worker must not be terminated by a refused pattern"
        );
    }
}

/// A tiling pattern: a tile of `width` x `height` units that has `content` and is repeated every
/// `step` units.
fn pattern(width: u32, height: u32, step: &str, resources: &str, content: &str) -> String {
    format!(
        "<< /Type /Pattern /PatternType 1 /PaintType 1 /TilingType 1 \
         /BBox [0 0 {width} {height}] /XStep {step} /YStep {step} /Resources << {resources} >> \
         /Length {} >>\nstream\n{content}\nendstream",
        content.len()
    )
}

/// A Letter page filled `fills` times with `pattern`.
fn tiled_page(fills: usize, pattern: String) -> Vec<u8> {
    let page = format!("/Pattern cs /P1 scn {}", "0 0 612 792 re f ".repeat(fills));
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Pattern << /P1 5 0 R >> >> >>"
            .to_owned(),
        format!("<< /Length {} >>\nstream\n{page}\nendstream", page.len()),
        pattern,
    ])
}

/// A Letter page with a letter of a Type 3 font that is filled with `pattern`.
fn type3_page(pattern: String) -> Vec<u8> {
    let page = "BT /T3 200 Tf 20 300 Td (A) Tj ET";
    let glyph = "1000 0 d0 /Pattern cs /P1 scn 0 0 1000 1000 re f";
    common::build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /T3 6 0 R >> >> >>"
            .to_owned(),
        format!("<< /Length {} >>\nstream\n{page}\nendstream", page.len()),
        pattern,
        "<< /Type /Font /Subtype /Type3 /FontBBox [0 0 1000 1000] \
         /FontMatrix [0.001 0 0 0.001 0 0] /FirstChar 65 /LastChar 65 /Widths [1000] \
         /Encoding << /Differences [65 /a] >> /CharProcs << /a 7 0 R >> \
         /Resources << /Pattern << /P1 5 0 R >> >> >>"
            .to_owned(),
        format!("<< /Length {} >>\nstream\n{glyph}\nendstream", glyph.len()),
    ])
}

/// What the estimates let through is stopped by the clock (#672): opaque tiles at the scale of a
/// thumbnail; content that takes long and is run once per repeat; many fills that take a moment
/// each; and a pattern in a glyph of a Type 3 font, which is drawn from a display list and must
/// neither come out as half a glyph nor be kept in the cache. Without the clock these renders run
/// into the timeout of 30 s, which ends the worker.
#[test]
fn tiling_patterns_that_take_too_long_are_stopped() {
    let long_content = format!("/G gs {}", "0.5 g 0 0 1 1 re f ".repeat(2000));
    let multiply = "/ExtGState << /G << /Type /ExtGState /BM /Multiply >> >>";
    let page_sized = |step| pattern(612, 792, step, "", "0.8 g 0 0 612 792 re f");
    let glyph_sized = pattern(1000, 1000, "0.5", "", "0.8 g 0 0 1000 1000 re f");
    let cases = [
        ("opaque", tiled_page(1, page_sized("0.1")), 0.209),
        (
            "long-content",
            tiled_page(1, pattern(1, 1, "1", multiply, &long_content)),
            1.0,
        ),
        ("many-fills", tiled_page(100_000, page_sized("300")), 0.5),
        ("type3", type3_page(glyph_sized), 1.0),
    ];

    std::thread::scope(|scope| {
        for (name, pdf, scale) in &cases {
            let scale = *scale;
            scope.spawn(move || {
                let file = common::temp_pdf(&format!("tiling-{name}"), pdf);
                let mut host = WorkerHost::new(
                    Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
                    HostConfig::default(),
                );
                let (doc, _) = host.open(file.as_ref()).expect(name);
                let started = Instant::now();
                let rendered = host.request(|request| WorkerRequest::Render {
                    request,
                    doc,
                    page_index: 0,
                    scale,
                    rotation: Rotation::None,
                });
                match rendered {
                    Err(HostError::Worker(ref error)) => {
                        assert_eq!(error.code, WorkerErrorCode::LimitExceeded, "{name}");
                        assert!(
                            error.detail.contains("tiling pattern takes too long"),
                            "{name}: stopped by something else: {}",
                            error.detail
                        );
                    }
                    ref other => {
                        panic!("{name}: expected HostError::Worker(LimitExceeded), got: {other:?}")
                    }
                }
                // The deadline is 10 s; the estimates would have refused it at once.
                let elapsed = started.elapsed();
                assert!(elapsed > Duration::from_secs(8), "{name}: {elapsed:?}");
                assert!(host.is_running(), "{name}: the worker must go on");
            });
        }
    });
}

/// Loading a Type 3 font runs the patterns of its glyphs too, and a font that fails to load is
/// replaced by another one without an error. So the clock leaves the loading alone (#672): this
/// one takes longer than the 10 s on a computer of 2026, and the page must still show its glyph,
/// a square, and not a letter of the other font.
#[test]
fn a_type3_font_that_takes_long_to_load_is_not_replaced() {
    let content = format!("/G gs 0 0 5 5 re f {}", "0 0 m 5 5 l n ".repeat(600));
    let multiply = "/ExtGState << /G << /Type /ExtGState /BM /Multiply >> >>";
    let file = common::temp_pdf(
        "tiling-type3-load",
        &type3_page(pattern(5, 5, "5", multiply, &content)),
    );
    let mut host = WorkerHost::new(
        Path::new(env!("CARGO_BIN_EXE_pdf_worker")),
        HostConfig {
            request_timeout: Duration::from_secs(180),
            ..HostConfig::default()
        },
    );
    let (doc, _) = host.open(file.as_ref()).expect("open");
    let rendered = host.request(|request| WorkerRequest::Render {
        request,
        doc,
        page_index: 0,
        scale: 0.25,
        rotation: Rotation::None,
    });
    let Ok(WorkerResponse::Rendered { raster, .. }) = rendered else {
        panic!("expected a page, got: {rendered:?}");
    };
    // The square is 200 pt wide, with its lower left corner at (20, 300): look near each corner.
    for (x, y) in [(30.0, 490.0), (210.0, 490.0), (30.0, 310.0), (210.0, 310.0)] {
        let (column, row) = ((x * 0.25) as usize, ((792.0 - y) * 0.25) as usize);
        let at = (row * raster.width as usize + column) * 4;
        let pixel = &raster.pixels[at..at + 3];
        assert!(pixel.iter().all(|c| *c < 128), "at ({x}, {y}): {pixel:?}");
    }
}
