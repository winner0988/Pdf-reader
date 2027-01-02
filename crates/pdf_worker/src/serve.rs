//! The worker's request loop: reads `WorkerRequest` frames, answers with `WorkerResponse` frames.
//!
//! Generic over the input and output streams so it can be tested in-process; `main` wires it to
//! stdin and stdout, which are the only channels the sandbox leaves the worker.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{Read, Write};
use std::time::Duration;

use ipc_contract::frame::{self, FrameError};
use ipc_contract::limits::{
    MAX_CREATE_SOURCES, MAX_DOCUMENT_BYTES, MAX_ERROR_MESSAGE_BYTES, MAX_LINKS_PER_PAGE,
    MAX_MERGE_SOURCES, MAX_OCR_PAGE_MILLIS, MAX_OUTLINE_DEPTH, MAX_OUTLINE_ITEMS, MAX_PAGE_BLOCKS,
    MAX_PAGE_COUNT, MAX_PAGE_SIDE_PT, MAX_PAGE_TEXT_CHARS, MAX_SCAN_PAGE_BYTES, MAX_SEARCH_HITS,
    MAX_SOURCE_BYTES, MAX_SOURCE_TEXT_BOXES, MAX_SOURCES_BYTES, MAX_STAMP_PNG_BYTES,
    MAX_STAMP_SOURCE_BYTES, MAX_TEXT_BYTES, MAX_UNDO_EDITS,
};
use ipc_contract::ocr::{check_language_data, is_language_name};
use ipc_contract::text::clean_display_text;
use ipc_contract::types::{
    AttachmentId, DocumentId, FieldId, ImageQuality, LinkId, MergeSourceId, OutlineItem,
    OutlineResult, PageLink, PageSize, Password, Rect, RequestId, Restrictions, Rotation,
    SanitizeOptions, TextBoxInfo, Watermark,
};
use ipc_contract::validate::{Validate, check_prepare_text_boxes_request, stamp_png_size};
use ipc_contract::worker::{
    CreateSource, FileHandle, FontData, InsertedTextBox, NewSignature, OcrFinished, OcrOutcome,
    OcrPageState, OpenedDocument, Raster, WorkerEdit, WorkerError, WorkerErrorCode, WorkerRequest,
    WorkerResponse,
};

use crate::engine::{
    DocumentOutline, EngineError, OcrKnown, PdfBuilder, PdfDocument, ScanPdfAssembler,
    SourceOutlineInput, TextBoxFont, build_merged_outline, build_scan_page, inspect_font,
    prepare_stamp_picture, prepare_text_box, prepare_text_boxes,
};
use crate::handle;
use crate::ocr::OcrError;
use crate::ocr_worker::{Job, OcrWorker};
use crate::password_key;
use crate::scan::ScanBudget;
use crate::signatures;

/// Serves requests until Shutdown or end of input.
pub fn serve<R: Read, W: Write>(mut input: R, mut output: W) -> Result<(), FrameError> {
    frame::send(&mut output, &WorkerResponse::hello())?;
    let mut documents: HashMap<DocumentId, PdfDocument> = HashMap::new();
    // The bytes each document was opened from (or last saved to), to open it again for undo
    // (ADR 0013). For a document opened with a password they are still encrypted; the password
    // itself is not kept: undo asks for it again (#94).
    let mut originals: HashMap<DocumentId, Vec<u8>> = HashMap::new();
    // Recognises the text of scanned pages on a thread of its own (B2-10).
    let mut ocr = OcrWorker::default();
    // Clean source copies and in-progress document for multi-file merge (B5-03, ADR 0032).
    let mut merge_sources: HashMap<MergeSourceId, KeptMergeSource> = HashMap::new();
    let mut merge_target: Option<MergeTarget> = None;
    // In-progress PDF assembled from scanned pages (B7-07, #689, ADR 0031).
    let mut scan_target: Option<ScanPdfAssembler> = None;

    // Wiped after decoding: an Open request may carry a password (MVP-16).
    while let Some(request) = frame::receive_wiped::<_, WorkerRequest>(&mut input)? {
        let response = match request {
            WorkerRequest::Open {
                request,
                doc,
                file,
                password,
            } => Some(open(
                &mut documents,
                &mut originals,
                request,
                doc,
                file,
                password,
            )),
            WorkerRequest::Render {
                request,
                doc,
                page_index,
                scale,
                rotation,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.render(page_index, scale, rotation.degrees()) {
                    Ok(page) => WorkerResponse::Rendered {
                        request,
                        raster: Raster {
                            width: page.width,
                            height: page.height,
                            pixels: page.rgba,
                        },
                    },
                    Err(engine) => render_engine_error(request, &engine),
                },
            }),
            WorkerRequest::RenderRegion {
                request,
                doc,
                page_index,
                scale,
                rotation,
                region,
                without_annotations,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => {
                    match document.render_region(
                        page_index,
                        scale,
                        rotation,
                        region,
                        without_annotations,
                    ) {
                        Ok(page) => WorkerResponse::Rendered {
                            request,
                            raster: Raster {
                                width: page.width,
                                height: page.height,
                                pixels: page.rgba,
                            },
                        },
                        Err(engine) => render_engine_error(request, &engine),
                    }
                }
            }),
            WorkerRequest::GetOutline { request, doc } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match outline(document) {
                    Ok(outline) => WorkerResponse::Outline { request, outline },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::GetLayers { request, doc } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.layers() {
                    Ok(layers) => WorkerResponse::Layers { request, layers },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::ToggleLayer {
                request,
                doc,
                index,
            } => Some(match documents.get_mut(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.toggle_layer(index) {
                    Ok(layers) => WorkerResponse::Layers { request, layers },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::GetPageLinks {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match page_links(document, page_index) {
                    Ok(links) => WorkerResponse::PageLinks {
                        request,
                        page_index,
                        links,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::GetPageFields {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.page_fields(page_index) {
                    Ok(fields) => WorkerResponse::PageFields {
                        request,
                        page_index,
                        fields,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::GetPageFieldProperties {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.page_field_properties(page_index) {
                    Ok(result) => WorkerResponse::PageFieldProperties {
                        request,
                        page_index,
                        result,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::DetectFormFields {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.detect_form_fields(page_index) {
                    Ok(result) => WorkerResponse::FieldDetection {
                        request,
                        page_index,
                        result,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::GetPageAnnotations {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.page_annotations(page_index) {
                    Ok(annotations) => WorkerResponse::PageAnnotations {
                        request,
                        page_index,
                        annotations,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::AnnotationSummary { request, doc } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.annotation_summary() {
                    Ok(summary) => WorkerResponse::AnnotationSummary { request, summary },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::AnnotationExport { request, doc } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.annotation_export() {
                    Ok(annotations) => WorkerResponse::AnnotationExport {
                        request,
                        annotations,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::FormDataExport { request, doc } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.form_data_export() {
                    Ok(data) => WorkerResponse::FormDataExport { request, data },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::GetPageBlocks {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.page_blocks(
                    page_index,
                    MAX_PAGE_BLOCKS as usize,
                    MAX_PAGE_TEXT_CHARS as usize,
                ) {
                    Ok(found) => WorkerResponse::PageBlocks {
                        request,
                        page_index,
                        source: found.source,
                        blocks: found.blocks,
                        truncated: found.truncated,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::ParseXfdf {
                request,
                doc,
                bytes,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.parse_xfdf(&bytes) {
                    Ok(outcome) => WorkerResponse::XfdfParsed { request, outcome },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::ParseFormData {
                request,
                doc,
                format,
                bytes,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.parse_form_data(format, &bytes) {
                    Ok(outcome) => WorkerResponse::FormDataParsed { request, outcome },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::GetTextBox {
                request,
                doc,
                page_index,
                annotation,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.text_box(page_index, annotation) {
                    Ok((model, style, overflow)) => WorkerResponse::TextBox {
                        request,
                        info: TextBoxInfo {
                            text: model.text,
                            font: model.font,
                            style,
                            view_only: model.view_only,
                            overflow,
                            line_step: model.step,
                        },
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::VerifySignatures { request, doc } => {
                // Signatures cover the bytes of the file, not the document as it is edited.
                Some(match (documents.get(&doc), originals.get(&doc)) {
                    (Some(document), Some(file)) => match signatures::verify(document, file) {
                        Ok(report) => WorkerResponse::Signatures { request, report },
                        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                    },
                    _ => error(
                        request,
                        WorkerErrorCode::UnknownDocument,
                        "unknown document",
                    ),
                })
            }
            WorkerRequest::ListEmptySignatureFields { request, doc } => {
                Some(match documents.get(&doc) {
                    Some(document) => match document.empty_signature_fields() {
                        Ok(fields) => WorkerResponse::EmptySignatureFields { request, fields },
                        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                    },
                    None => error(
                        request,
                        WorkerErrorCode::UnknownDocument,
                        "unknown document",
                    ),
                })
            }
            WorkerRequest::SummariseRedactions { request, doc } => {
                Some(match documents.get(&doc) {
                    None => error(
                        request,
                        WorkerErrorCode::UnknownDocument,
                        "unknown document",
                    ),
                    Some(document) => match document.redaction_summary() {
                        Ok(summary) => WorkerResponse::RedactionSummary { request, summary },
                        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                    },
                })
            }
            WorkerRequest::CheckAccessibility { request, doc } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.accessibility_check() {
                    Ok(report) => WorkerResponse::AccessibilityReport { request, report },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::FindPersonalData {
                request,
                doc,
                query,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.find_personal_data(&query) {
                    Ok(matches) => WorkerResponse::PersonalDataMatches { request, matches },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::RenderPng {
                request,
                doc,
                page_index,
                scale,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.render_png(page_index, scale) {
                    Ok(png) => WorkerResponse::Png { request, png },
                    Err(engine) => render_engine_error(request, &engine),
                },
            }),
            WorkerRequest::RenderJpeg {
                request,
                doc,
                page_index,
                scale,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.render_jpeg(page_index, scale) {
                    Ok(jpeg) => WorkerResponse::Jpeg { request, jpeg },
                    Err(engine) => render_engine_error(request, &engine),
                },
            }),
            WorkerRequest::RenderTiff {
                request,
                doc,
                page_index,
                scale,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.render_tiff(page_index, scale) {
                    Ok(tiff) => WorkerResponse::Tiff { request, tiff },
                    Err(engine) => render_engine_error(request, &engine),
                },
            }),
            WorkerRequest::GetPageText {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => {
                    match document.page_text(page_index, MAX_PAGE_TEXT_CHARS as usize) {
                        Ok(text) => WorkerResponse::PageText {
                            request,
                            page_index,
                            text,
                        },
                        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                    }
                }
            }),
            WorkerRequest::SearchPage {
                request,
                doc,
                page_index,
                query,
                case_sensitive,
                max_hits,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => {
                    let max_hits = max_hits.min(MAX_SEARCH_HITS) as usize;
                    match document.search_page(page_index, &query, case_sensitive, max_hits) {
                        Ok(found) => WorkerResponse::PageSearched {
                            request,
                            page_index,
                            hits: found.hits,
                            has_text: found.has_text,
                        },
                        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                    }
                }
            }),
            WorkerRequest::Edit { request, doc, edit } => Some(match documents.get_mut(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) if document.reopen_first() => engine_error(
                    request,
                    &EngineError::AlreadyWritten,
                    WorkerErrorCode::Internal,
                ),
                Some(document) => match apply(document, &edit) {
                    Ok(old_number) => match page_sizes(document) {
                        Ok(pages) => {
                            let page_labels = document.page_labels().unwrap_or(None);
                            WorkerResponse::Edited {
                                request,
                                pages,
                                page_labels,
                                redo_differs: false,
                                old_number,
                            }
                        }
                        Err(err) => err.into_response(request, WorkerErrorCode::Internal),
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
                },
            }),
            WorkerRequest::Revert {
                request,
                doc,
                edits,
                password,
            } => Some(revert(
                &mut documents,
                &originals,
                request,
                doc,
                &edits,
                password.as_ref(),
                false,
            )),
            WorkerRequest::Reopen {
                request,
                doc,
                edits,
                password,
            } => Some(revert(
                &mut documents,
                &originals,
                request,
                doc,
                &edits,
                password.as_ref(),
                true,
            )),
            WorkerRequest::Rebase { request, doc, file } => Some(if documents.contains_key(&doc) {
                match read_limited(handle::take_file(file), MAX_DOCUMENT_BYTES) {
                    Ok(bytes) => {
                        originals.insert(doc, bytes);
                        // The file that was checked has taken the document's file's place: what
                        // the redactions removed is not needed any more (B2-20).
                        if let Some(document) = documents.get_mut(&doc) {
                            document.rebased();
                        }
                        WorkerResponse::Rebased { request }
                    }
                    Err(response) => response(request),
                }
            } else {
                error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                )
            }),
            WorkerRequest::WriteIdentifier {
                request,
                doc,
                file,
                identifier,
                password,
            } => Some(match originals.get(&doc) {
                Some(bytes) if documents.contains_key(&doc) => write_identifier(
                    bytes,
                    request,
                    file,
                    identifier.as_ref(),
                    password.as_ref().map(Password::as_str),
                ),
                _ => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
            }),
            WorkerRequest::PrepareSignature {
                request,
                doc,
                file,
                signature,
            } => Some(match originals.get(&doc) {
                Some(bytes) if documents.contains_key(&doc) => {
                    prepare_signature(bytes, request, file, &signature)
                }
                _ => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
            }),
            WorkerRequest::Save { request, doc, file } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => save(document, originals.get(&doc), request, file),
            }),
            WorkerRequest::PrivacyCopy {
                request,
                doc,
                file,
                id,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => privacy_copy(document, request, file, &id),
            }),
            WorkerRequest::SanitizedCopy {
                request,
                doc,
                file,
                id,
                options,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => sanitized_copy(document, request, file, &id, options),
            }),
            WorkerRequest::CompressedCopy {
                request,
                doc,
                file,
                quality,
                max_side,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => compressed_copy(document, request, file, quality, max_side),
            }),
            WorkerRequest::SearchableCopy { request, doc, file } => {
                Some(match documents.get(&doc) {
                    None => error(
                        request,
                        WorkerErrorCode::UnknownDocument,
                        "unknown document",
                    ),
                    Some(document) => searchable_copy(document, request, file),
                })
            }
            WorkerRequest::ExifCleanCopy { request, doc, file } => {
                Some(match documents.get(&doc) {
                    None => error(
                        request,
                        WorkerErrorCode::UnknownDocument,
                        "unknown document",
                    ),
                    Some(document) => exif_clean_copy(document, request, file),
                })
            }
            WorkerRequest::EncryptedCopy {
                request,
                doc,
                file,
                open_password,
                owner_password,
                restrictions,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => encrypted_copy(
                    document,
                    request,
                    file,
                    open_password.as_ref().map(Password::as_str),
                    owner_password.as_str(),
                    restrictions,
                ),
            }),
            WorkerRequest::DecryptedCopy {
                request,
                doc,
                file,
                password,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => decrypted_copy(document, request, file, password.as_str()),
            }),
            WorkerRequest::WatermarkCopy {
                request,
                doc,
                file,
                watermark,
                picture,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => watermark_copy(
                    document,
                    request,
                    file,
                    &watermark.into(),
                    picture.as_deref(),
                ),
            }),
            WorkerRequest::PageMarksCopy {
                request,
                doc,
                file,
                marks,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => page_marks_copy(document, request, file, &marks),
            }),
            WorkerRequest::PrepareSource {
                request,
                file,
                password,
            } => Some(prepare_source(request, file, password)),
            WorkerRequest::PrepareStampImage { request, file } => {
                Some(prepare_stamp_image(request, file))
            }
            WorkerRequest::PrepareTextBox {
                request,
                font,
                text,
            } => Some(prepare_text(request, &font, &text)),
            WorkerRequest::PrepareTextBoxes {
                request,
                font,
                texts,
            } => Some(prepare_texts(request, &font, &texts)),
            WorkerRequest::InspectFont { request, bytes } => {
                Some(inspect_font_request(request, &bytes))
            }
            WorkerRequest::SavePages {
                request,
                doc,
                pages,
                file,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => save_pages(document, request, &pages, file),
            }),
            WorkerRequest::ExportDocx {
                request,
                doc,
                pages,
                file,
                keep_layout,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => export_docx(document, request, &pages, keep_layout, file),
            }),
            WorkerRequest::CreatePdf {
                request,
                sources,
                file,
            } => Some(create_pdf(request, &sources, file)),
            WorkerRequest::OcrLoad {
                request,
                language,
                data,
            } => {
                let response = ocr_load(&mut ocr, request, &language, data);
                // Loading dropped the pages that were waiting.
                documents.values_mut().for_each(PdfDocument::ocr_stopped);
                Some(response)
            }
            WorkerRequest::OcrPage {
                request,
                doc,
                page_index,
                max_millis,
            } => Some(match documents.get_mut(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => ocr_page(&ocr, document, request, doc, page_index, max_millis),
            }),
            WorkerRequest::OcrPoll { request } => Some(ocr_poll(&ocr, &mut documents, request)),
            WorkerRequest::OcrStop { request } => {
                ocr.stop();
                documents.values_mut().for_each(PdfDocument::ocr_stopped);
                Some(WorkerResponse::OcrStopped { request })
            }
            WorkerRequest::GetAttachments { request, doc } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => WorkerResponse::Attachments {
                    request,
                    attachments: document.list_attachments(),
                },
            }),
            WorkerRequest::GetDocumentProperties { request, doc } => {
                Some(match documents.get(&doc) {
                    None => error(
                        request,
                        WorkerErrorCode::UnknownDocument,
                        "unknown document",
                    ),
                    Some(document) => match document.document_properties() {
                        Ok(properties) => WorkerResponse::DocumentProperties {
                            request,
                            properties,
                        },
                        Err(err) => error(request, WorkerErrorCode::Corrupted, &err.to_string()),
                    },
                })
            }
            WorkerRequest::GetDocumentFonts { request, doc } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.document_fonts() {
                    Ok(fonts) => WorkerResponse::DocumentFonts { request, fonts },
                    Err(err) => error(request, WorkerErrorCode::Corrupted, &err.to_string()),
                },
            }),
            WorkerRequest::GetRecognisedWords {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.recognised_words(page_index) {
                    Ok(result) => WorkerResponse::RecognisedWords {
                        request,
                        page_index,
                        result,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::GetEditableLines {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.editable_lines(page_index) {
                    Ok(result) => WorkerResponse::EditableLines {
                        request,
                        page_index,
                        result,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::CheckEditableLine {
                request,
                doc,
                page_index,
                line,
                expected,
                text,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => {
                    match document.check_editable_line(page_index, line, &expected, &text) {
                        Ok(check) => WorkerResponse::EditableLineChecked { request, check },
                        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                    }
                }
            }),
            WorkerRequest::GetOcrPageText {
                request,
                doc,
                page_index,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => match document.ocr_page_text(page_index) {
                    Ok(text) => WorkerResponse::OcrPageText {
                        request,
                        page_index,
                        text,
                    },
                    Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
                },
            }),
            WorkerRequest::WriteAttachment {
                request,
                doc,
                attachment,
                file,
            } => Some(match documents.get(&doc) {
                None => error(
                    request,
                    WorkerErrorCode::UnknownDocument,
                    "unknown document",
                ),
                Some(document) => write_attachment(document, request, attachment, file),
            }),
            // Requests are handled one at a time, so there is nothing in flight to cancel.
            WorkerRequest::Cancel { .. } => None,
            WorkerRequest::Close { doc } => {
                documents.remove(&doc);
                originals.remove(&doc);
                None
            }
            WorkerRequest::MergeAddSource {
                request,
                source,
                file,
                password,
            } => Some(merge_add_source(
                &mut merge_sources,
                request,
                source,
                file,
                password,
            )),
            WorkerRequest::MergeRemoveSource { request, source } => Some(merge_remove_source(
                &mut merge_sources,
                &mut merge_target,
                request,
                source,
            )),
            WorkerRequest::MergeAppend {
                request,
                source,
                first,
                text_boxes,
            } => Some(merge_append(
                &merge_sources,
                &mut merge_target,
                request,
                source,
                first,
                &text_boxes,
            )),
            WorkerRequest::MergeWrite {
                request,
                titles,
                untitled,
                identifier,
                file,
            } => Some(merge_write(
                &merge_sources,
                &mut merge_target,
                request,
                titles,
                &untitled,
                identifier,
                file,
            )),
            WorkerRequest::ScanAddPage {
                request,
                bytes,
                dpi,
            } => Some(scan_add_page(request, &bytes, dpi)),
            WorkerRequest::ScanAppendPage {
                request,
                first,
                pdf_bytes,
                rotation,
            } => Some(scan_append_page(
                &mut scan_target,
                request,
                first,
                &pdf_bytes,
                rotation,
            )),
            WorkerRequest::ScanWritePdf { request, file } => {
                Some(scan_write_pdf(&mut scan_target, request, file))
            }
            WorkerRequest::ScanBuildSource { request } => {
                Some(scan_build_source(&mut scan_target, request))
            }
            WorkerRequest::Shutdown => break,
        };
        if let Some(response) = response {
            frame::send(&mut output, &response)?;
        }
    }
    Ok(())
}

/// Opens a document; `password` (MVP-16) is wiped when this returns, whatever happened.
fn open(
    documents: &mut HashMap<DocumentId, PdfDocument>,
    originals: &mut HashMap<DocumentId, Vec<u8>>,
    request: RequestId,
    doc: DocumentId,
    file: FileHandle,
    password: Option<Password>,
) -> WorkerResponse {
    let bytes = match read_limited(handle::take_file(file), MAX_DOCUMENT_BYTES) {
        Ok(bytes) => bytes,
        Err(response) => return response(request),
    };
    let document = match PdfDocument::open(&bytes, password.as_ref().map(Password::as_str)) {
        Ok(document) => document,
        Err(EngineError::Encrypted) => return password_needed(request, &bytes),
        Err(engine) => return engine_error(request, &engine, WorkerErrorCode::Corrupted),
    };
    match document.page_count() {
        Ok(0) => return error(request, WorkerErrorCode::Corrupted, "document has no pages"),
        Ok(count) if count > MAX_PAGE_COUNT => {
            return error(request, WorkerErrorCode::LimitExceeded, "too many pages");
        }
        Ok(_) => {}
        Err(engine) => return engine_error(request, &engine, WorkerErrorCode::Corrupted),
    }
    let pages = match page_sizes(&document) {
        Ok(pages) => pages,
        Err(err) => return err.into_response(request, WorkerErrorCode::Corrupted),
    };
    let has_outline = document.has_outline();
    let has_form = document.has_form();
    let security = document.active_content(ScanBudget::default());
    let permissions = document.permissions();
    let encrypted = document.is_encrypted();
    let signed = document.is_signed();
    let identifier = document.identifier();
    let page_labels = document.page_labels().unwrap_or(None);
    let oc_summary = document.oc_properties_summary();
    documents.insert(doc, document);
    originals.insert(doc, bytes);
    WorkerResponse::Opened {
        request,
        document: OpenedDocument {
            pages,
            has_outline,
            has_form,
            security,
            permissions,
            encrypted,
            signed,
            identifier,
            page_labels,
            hidden_layer_count: oc_summary.hidden_layer_count,
            hidden_layers_truncated: oc_summary.scan_truncated,
        },
    }
}

#[derive(Debug)]
enum PageSizesError {
    Engine(EngineError),
    LimitExceeded(&'static str),
    Corrupted(&'static str),
}

impl PageSizesError {
    fn into_response(
        self,
        request: RequestId,
        fallback_engine_code: WorkerErrorCode,
    ) -> WorkerResponse {
        match self {
            Self::LimitExceeded(msg) => error(request, WorkerErrorCode::LimitExceeded, msg),
            Self::Corrupted(msg) => error(request, WorkerErrorCode::Corrupted, msg),
            Self::Engine(engine) => engine_error(request, &engine, fallback_engine_code),
        }
    }
}

/// The size of every page, as `Opened` and `Edited` report them.
fn page_sizes(document: &PdfDocument) -> Result<Vec<PageSize>, PageSizesError> {
    let count = document.page_count().map_err(PageSizesError::Engine)?;
    let mut pages = Vec::with_capacity(count as usize);
    for index in 0..count {
        let (width_pt, height_pt) = document.page_size(index).map_err(PageSizesError::Engine)?;
        let size = PageSize {
            width_pt,
            height_pt,
        };
        if size.validate().is_err() {
            return if size.width_pt > MAX_PAGE_SIDE_PT || size.height_pt > MAX_PAGE_SIDE_PT {
                Err(PageSizesError::LimitExceeded("page too large"))
            } else {
                Err(PageSizesError::Corrupted("invalid page size"))
            };
        }
        pages.push(size);
    }
    Ok(pages)
}

/// Opens `doc` again from the bytes it was opened from (or last saved to) and applies `edits` in
/// order (undo, ADR 0013); a document opened with a password needs it again. The document is
/// replaced only once every edit is applied: until then, and if one fails, it stays as it was.
///
/// With `same`, the edits are the ones it has (`WorkerRequest::Reopen`): it must be the same
/// again, and what is not in the file goes over to it.
///
/// An edit made on a document that was written, and could not be opened again before it, may name
/// an annotation, a field or a bookmark by a number that another one has now (#1031). Checked
/// right before each such edit, as a later one may take the page away that shows it.
fn revert(
    documents: &mut HashMap<DocumentId, PdfDocument>,
    originals: &HashMap<DocumentId, Vec<u8>>,
    request: RequestId,
    doc: DocumentId,
    edits: &[WorkerEdit],
    password: Option<&Password>,
    same: bool,
) -> WorkerResponse {
    if !documents.contains_key(&doc) {
        return error(
            request,
            WorkerErrorCode::UnknownDocument,
            "unknown document",
        );
    }
    let Some(bytes) = originals.get(&doc) else {
        return error(
            request,
            WorkerErrorCode::UnknownDocument,
            "unknown document",
        );
    };
    if edits.len() > MAX_UNDO_EDITS as usize {
        return error(request, WorkerErrorCode::LimitExceeded, "too many edits");
    }
    let mut document = match PdfDocument::open(bytes, password.map(Password::as_str)) {
        Ok(document) => document,
        Err(engine) => return engine_error(request, &engine, WorkerErrorCode::Corrupted),
    };
    let names_the_same = |index, document: &PdfDocument| match documents.get(&doc) {
        Some(before) => before.names_the_same(index, document),
        None => Ok(true),
    };
    for (index, edit) in edits.iter().enumerate() {
        match names_the_same(index, &document) {
            Ok(true) => {}
            Ok(false) => {
                return error(
                    request,
                    if same {
                        WorkerErrorCode::Internal
                    } else {
                        WorkerErrorCode::Renumbered
                    },
                    "an edit would change something else when made again",
                );
            }
            Err(engine) => return engine_error(request, &engine, WorkerErrorCode::Internal),
        }
        if let Err(engine) = apply(&mut document, edit) {
            return engine_error(request, &engine, WorkerErrorCode::Internal);
        }
    }
    let redo_differs = !same && !names_the_same(edits.len(), &document).unwrap_or(false);
    match page_sizes(&document) {
        Ok(pages) => {
            if same && let Some(before) = documents.get_mut(&doc) {
                let taken = if page_sizes(before).is_ok_and(|before| before == pages) {
                    document.take_view(before)
                } else {
                    Ok(false)
                };
                match taken {
                    Ok(true) => {}
                    Ok(false) => {
                        return error(
                            request,
                            WorkerErrorCode::Internal,
                            "the document is not the same when opened again",
                        );
                    }
                    Err(engine) => {
                        return engine_error(request, &engine, WorkerErrorCode::Internal);
                    }
                }
            }
            let page_labels = document.page_labels().unwrap_or(None);
            documents.insert(doc, document);
            WorkerResponse::Edited {
                request,
                pages,
                page_labels,
                redo_differs,
                old_number: false,
            }
        }
        Err(err) => err.into_response(request, WorkerErrorCode::Internal),
    }
}

/// Applies an edit to the document in memory (ADR 0013).
/// Returns whether the edit was made on a written (`stale`) document and named an annotation, a
/// form field or a bookmark by its object number (`about_to_name` returned `Some`, #1035).
pub fn apply(document: &mut PdfDocument, edit: &WorkerEdit) -> Result<bool, EngineError> {
    document.before_edit()?;
    // Asked after that: it may have repaired the document.
    let (objects, stale) = (document.object_count(), document.is_stale());
    let named = document.about_to_name(&names(edit));
    let old_number = named.is_some();
    let made = make(document, edit);
    document.edit_tried(objects, stale, made.is_ok());
    // A repair on the way took the edits before this one away too, whatever became of this one.
    document.after_edit()?;
    if made.is_ok() {
        document.edit_made(named);
    }
    made.map(|()| old_number)
}

/// The object numbers `edit` names annotations, form fields and bookmarks by. A link is named by
/// its place on the page, and text by its place and its words.
fn names(edit: &WorkerEdit) -> BTreeSet<u32> {
    let fields = |fields: &[FieldId]| fields.iter().map(|field| field.0).collect();
    match edit {
        WorkerEdit::AddReply {
            in_reply_to: annotation,
            ..
        }
        | WorkerEdit::DeleteAnnotation { annotation, .. }
        | WorkerEdit::SetHighlightColor { annotation, .. }
        | WorkerEdit::SetNoteText { annotation, .. }
        | WorkerEdit::SetAnnotationRect { annotation, .. }
        | WorkerEdit::SetPictureAngle { annotation, .. }
        | WorkerEdit::SetTextBox { annotation, .. }
        | WorkerEdit::SetTextBoxCallout { annotation, .. }
        | WorkerEdit::SetLineEnds { annotation, .. }
        | WorkerEdit::SetShapeStyle { annotation, .. }
        | WorkerEdit::SetShapeVertices { annotation, .. }
        | WorkerEdit::SetShapeCloudy { annotation, .. } => BTreeSet::from([annotation.0]),
        WorkerEdit::SetFieldValue { field, .. }
        | WorkerEdit::UpdateField { field, .. }
        | WorkerEdit::MoveField { field, .. }
        | WorkerEdit::DeleteField { field } => BTreeSet::from([field.0]),
        WorkerEdit::SetTabOrder { fields: order, .. } => fields(order),
        // A radio button may join a group that is there.
        WorkerEdit::AddField { properties, .. } => fields(properties.radio_group.as_slice()),
        WorkerEdit::AddFields { fields: new, .. } => new
            .iter()
            .filter_map(|field| field.properties.radio_group)
            .map(|group| group.0)
            .collect(),
        WorkerEdit::ImportFormData { fields } => fields
            .iter()
            .flat_map(|value| value.widgets.iter().map(|widget| widget.field.0))
            .collect(),
        WorkerEdit::AddBookmark { parent, .. } => parent.iter().map(|id| id.0).collect(),
        WorkerEdit::RenameBookmark { id, .. } | WorkerEdit::DeleteBookmark { id } => {
            BTreeSet::from([id.0])
        }
        WorkerEdit::MoveBookmark { id, parent, .. } => {
            parent.iter().chain([id]).map(|id| id.0).collect()
        }
        WorkerEdit::RotatePages { .. }
        | WorkerEdit::DeletePages { .. }
        | WorkerEdit::MovePages { .. }
        | WorkerEdit::InsertBlankPage { .. }
        | WorkerEdit::InsertPages { .. }
        | WorkerEdit::ReplacePages { .. }
        | WorkerEdit::CropPages { .. }
        | WorkerEdit::AddHighlight { .. }
        | WorkerEdit::AddNote { .. }
        | WorkerEdit::AddInk { .. }
        | WorkerEdit::AddStamp { .. }
        | WorkerEdit::AddSymbol { .. }
        | WorkerEdit::AddImageStamp { .. }
        | WorkerEdit::PlaceTextBox { .. }
        | WorkerEdit::AddShape { .. }
        | WorkerEdit::AddWatermark { .. }
        | WorkerEdit::ImportAnnotations { .. }
        | WorkerEdit::AddRedaction { .. }
        | WorkerEdit::AddRedactionGroup { .. }
        | WorkerEdit::ApplyRedactions
        | WorkerEdit::AddLink { .. }
        | WorkerEdit::SetLinkTarget { .. }
        | WorkerEdit::DeleteLink { .. }
        | WorkerEdit::CorrectRecognisedText { .. }
        | WorkerEdit::EditTextLine { .. }
        | WorkerEdit::FlattenForm
        | WorkerEdit::ResetForm => BTreeSet::new(),
    }
}

fn make(document: &mut PdfDocument, edit: &WorkerEdit) -> Result<(), EngineError> {
    match edit {
        WorkerEdit::RotatePages { pages, degrees } => document.rotate_pages(pages, *degrees)?,
        WorkerEdit::DeletePages { pages } => document.delete_pages(pages)?,
        WorkerEdit::MovePages { pages, before } => document.move_pages(pages, *before)?,
        WorkerEdit::InsertBlankPage { at, like } => document.insert_blank_page(*at, *like)?,
        WorkerEdit::InsertPages {
            at,
            source,
            text_boxes,
        } => document.insert_pages(*at, source, text_boxes)?,
        WorkerEdit::ReplacePages {
            first,
            count,
            source,
            text_boxes,
            from,
            to,
        } => document.replace_pages(*first, *count, source, text_boxes, *from, *to)?,
        WorkerEdit::AddHighlight {
            mark_kind,
            marks,
            color,
            author,
        } => document.add_text_marks_with_author(*mark_kind, marks, *color, author.as_deref())?,
        WorkerEdit::AddNote {
            page,
            at,
            text,
            author,
        } => document.add_note_with_author(*page, *at, text, author.as_deref())?,
        WorkerEdit::AddReply {
            page,
            in_reply_to,
            text,
            author,
        } => document.add_reply(*page, *in_reply_to, text, author.as_deref())?,
        WorkerEdit::DeleteAnnotation { page, annotation } => {
            document.delete_annotation(*page, *annotation)?;
        }
        WorkerEdit::SetHighlightColor {
            page,
            annotation,
            color,
        } => document.set_highlight_color(*page, *annotation, *color)?,
        WorkerEdit::SetNoteText {
            page,
            annotation,
            text,
        } => document.set_note_text(*page, *annotation, text)?,
        WorkerEdit::SetFieldValue { page, field, value } => {
            document.set_field_value(*page, *field, value)?;
        }
        WorkerEdit::FlattenForm => document.flatten_form()?,
        WorkerEdit::ResetForm => document.reset_form()?,
        WorkerEdit::AddRedaction { page, rect } => document.add_redaction(*page, *rect)?,
        WorkerEdit::AddRedactionGroup { page, rects } => {
            document.add_redaction_group(*page, rects)?
        }
        WorkerEdit::ApplyRedactions => document.apply_redactions()?,
        WorkerEdit::AddInk {
            page,
            strokes,
            color,
            width,
            author,
        } => document.add_ink_with_author(*page, strokes, *color, *width, author.as_deref())?,
        WorkerEdit::AddStamp {
            page,
            rect,
            stamp,
            author,
        } => document.add_stamp_with_author(*page, *rect, *stamp, author.as_deref())?,
        WorkerEdit::AddSymbol {
            page,
            rect,
            symbol,
            color,
            author,
        } => {
            document.add_symbol_with_author(*page, *rect, *symbol, *color, author.as_deref())?;
        }
        WorkerEdit::AddShape {
            page,
            shape,
            color,
            width,
            author,
        } => document.add_shape_with_author(*page, shape, *color, *width, author.as_deref())?,
        WorkerEdit::SetLineEnds {
            page,
            annotation,
            from,
            to,
        } => document.set_line_ends(
            *page,
            *annotation,
            ipc_contract::types::LineEnds {
                from: *from,
                to: *to,
            },
        )?,
        WorkerEdit::SetShapeStyle {
            page,
            annotation,
            color,
            width,
        } => document.set_shape_style(*page, *annotation, *color, *width)?,
        WorkerEdit::SetShapeVertices {
            page,
            annotation,
            vertices,
        } => document.set_shape_vertices(*page, *annotation, vertices)?,
        WorkerEdit::SetShapeCloudy {
            page,
            annotation,
            cloudy,
        } => document.set_shape_cloudy(*page, *annotation, *cloudy)?,
        WorkerEdit::SetAnnotationRect {
            page,
            annotation,
            rect,
        } => document.set_annotation_rect(*page, *annotation, *rect)?,
        WorkerEdit::AddImageStamp {
            page,
            rect,
            png,
            author,
        } => {
            document.add_image_stamp_with_author(*page, *rect, png, author.as_deref())?;
        }
        WorkerEdit::PlaceTextBox {
            page,
            rect,
            model,
            style,
            callout,
            author,
        } => {
            document.place_text_box_with_author(
                *page,
                *rect,
                model,
                style,
                callout.as_ref(),
                author.as_deref(),
            )?;
        }
        WorkerEdit::SetTextBox {
            page,
            annotation,
            model,
            style,
            rect,
        } => {
            document.set_text_box(*page, *annotation, model.as_ref(), style, *rect)?;
        }
        WorkerEdit::SetTextBoxCallout {
            page,
            annotation,
            callout,
        } => {
            document.set_text_box_callout(*page, *annotation, callout.as_ref())?;
        }
        WorkerEdit::SetPictureAngle {
            page,
            annotation,
            degrees,
        } => document.set_picture_angle(*page, *annotation, *degrees)?,
        WorkerEdit::AddBookmark {
            parent,
            index,
            title,
            page,
        } => {
            document.add_bookmark(*parent, *index, title, *page)?;
        }
        WorkerEdit::RenameBookmark { id, title } => {
            document.rename_bookmark(*id, title)?;
        }
        WorkerEdit::DeleteBookmark { id } => {
            document.delete_bookmark(*id)?;
        }
        WorkerEdit::MoveBookmark { id, parent, index } => {
            document.move_bookmark(*id, *parent, *index)?;
        }
        WorkerEdit::CropPages { pages, margins } => document.crop_pages(pages, *margins)?,
        WorkerEdit::AddWatermark {
            pages,
            watermark,
            png,
        } => {
            let watermark: Watermark = watermark.clone().into();
            document.add_watermark(pages, &watermark, png.as_deref())?;
        }
        WorkerEdit::AddLink { page, rect, target } => {
            document.add_link(*page, *rect, target)?;
        }
        WorkerEdit::SetLinkTarget { link, target } => {
            document.set_link_target(*link, target)?;
        }
        WorkerEdit::DeleteLink { link } => {
            document.delete_link(*link)?;
        }
        WorkerEdit::CorrectRecognisedText {
            page,
            word,
            expected,
            text,
        } => {
            document.correct_recognised_text(*page, *word, expected, text)?;
        }
        WorkerEdit::EditTextLine {
            page,
            line,
            expected,
            text,
            model,
            ocr_lines,
        } => {
            document.edit_text_line(
                *page,
                *line,
                expected,
                text,
                model.as_ref(),
                ocr_lines.as_deref(),
            )?;
        }
        WorkerEdit::ImportAnnotations { items } => {
            document.import_annotations(items)?;
        }
        WorkerEdit::ImportFormData { fields } => {
            document.import_form_data(fields)?;
        }
        WorkerEdit::AddField {
            page,
            field_kind,
            rect,
            properties,
        } => {
            let _ = document.add_field(*page, *field_kind, *rect, properties)?;
        }
        WorkerEdit::UpdateField { field, properties } => {
            document.update_field(*field, properties)?;
        }
        WorkerEdit::MoveField { field, rect } => {
            document.move_field(*field, *rect)?;
        }
        WorkerEdit::DeleteField { field } => {
            document.delete_field(*field)?;
        }
        WorkerEdit::SetTabOrder { page, fields } => {
            document.set_tab_order(*page, fields)?;
        }
        WorkerEdit::AddFields { page, fields } => {
            document.add_fields(*page, fields)?;
        }
    }
    document.clear_text_cache();
    Ok(())
}

/// Makes `text` in the font `font` (not trusted) into the model of a text box (B2-28): or says
/// why the font or the text cannot be used.
fn prepare_text(request: RequestId, font: &FontData, text: &str) -> WorkerResponse {
    let font = TextBoxFont {
        bytes: &font.bytes,
        face: font.face,
        name: &font.name,
    };
    match prepare_text_box(&font, text) {
        Ok(model) => WorkerResponse::TextBoxPrepared { request, model },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Makes each text in `texts` in the font `font` into a text box model (B3-23, Issue #381).
fn prepare_texts(request: RequestId, font: &FontData, texts: &[String]) -> WorkerResponse {
    if let Err(err) = check_prepare_text_boxes_request(texts) {
        return error(request, WorkerErrorCode::InvalidRequest, &err.to_string());
    }
    let font = TextBoxFont {
        bytes: &font.bytes,
        face: font.face,
        name: &font.name,
    };
    let models = prepare_text_boxes(&font, texts);
    WorkerResponse::TextBoxesPrepared { request, models }
}

/// Inspects the bytes of a font file to be imported (B2-32, ADR 0018).
fn inspect_font_request(request: RequestId, bytes: &[u8]) -> WorkerResponse {
    match inspect_font(bytes) {
        Ok(faces) => WorkerResponse::FontInspected { request, faces },
        Err(refusal) => engine_error(
            request,
            &EngineError::Font(refusal),
            WorkerErrorCode::Internal,
        ),
    }
}

/// Makes the picture behind the read-only handle `file` into what a stamp is made of (B2-08).
fn prepare_stamp_image(request: RequestId, file: FileHandle) -> WorkerResponse {
    let bytes = match read_limited(handle::take_file(file), MAX_STAMP_SOURCE_BYTES as u64) {
        Ok(bytes) => bytes,
        Err(response) => return response(request),
    };
    match prepare_stamp_picture(&bytes) {
        Ok(picture) => WorkerResponse::StampImage {
            request,
            png: picture.png,
            width: picture.width,
            height: picture.height,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
    }
}

/// Writes the document to the write-only handle `file` (ADR 0013). The handle is closed when
/// this returns; the main process checks the file before it replaces anything with it.
/// `original`: the bytes of its file.
fn save(
    document: &PdfDocument,
    original: Option<&Vec<u8>>,
    request: RequestId,
    file: FileHandle,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    if let Some(original) = original
        && document.is_its_file()
    {
        return match std::io::Write::write_all(&mut file, original) {
            Ok(()) => WorkerResponse::Saved {
                request,
                bytes: original.len() as u64,
                incremental: true,
                redaction: None,
            },
            Err(error) => engine_error(
                request,
                &EngineError::Write(error),
                WorkerErrorCode::Internal,
            ),
        };
    }
    match document.save_checked(&mut file) {
        Ok(written) => WorkerResponse::Saved {
            request,
            bytes: written.bytes,
            incremental: written.incremental,
            redaction: written.redaction,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes attachment `attachment` of `document`, decoded, to `file` (a write-only handle to a new
/// file of the main process, ADR 0025). An id the document does not list is refused.
fn write_attachment(
    document: &PdfDocument,
    request: RequestId,
    attachment: AttachmentId,
    file: FileHandle,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.write_attachment(attachment, &mut file) {
        Ok(bytes) => WorkerResponse::AttachmentWritten { request, bytes },
        // MuPDF could not decode it: damaged, or a compression bomb.
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
    }
}

/// Writes `bytes`, the file a document was opened from or last saved to, to `file` (a handle like
/// `save`'s) with the app's document identifier put into its metadata or taken out (B3-05, ADR
/// 0010): appended, the file's own bytes first. The open document is not changed.
fn write_identifier(
    bytes: &[u8],
    request: RequestId,
    file: FileHandle,
    identifier: Option<&[u8; 16]>,
    password: Option<&str>,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match crate::engine::write_identifier(bytes, password, identifier, &mut file) {
        Ok(bytes) => WorkerResponse::Saved {
            request,
            bytes,
            incremental: true,
            redaction: None,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes to `file`, a handle like `save`'s, the saved file `bytes` with a signature field that
/// keeps room for the signature (B3-06, ADR 0020).
fn prepare_signature(
    bytes: &[u8],
    request: RequestId,
    file: FileHandle,
    signature: &NewSignature,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match crate::engine::prepare_signature(bytes, signature, &mut file) {
        Ok(prepared) => WorkerResponse::SignaturePrepared {
            request,
            bytes: prepared.bytes,
            contents_start: prepared.contents_start,
            contents_end: prepared.contents_end,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes the privacy export of `document` (B2-03) to `file`, a handle like `save`'s.
fn encrypted_copy(
    document: &PdfDocument,
    request: RequestId,
    file: FileHandle,
    open_password: Option<&str>,
    owner_password: &str,
    restrictions: Restrictions,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.encrypted_copy(open_password, owner_password, restrictions, &mut file) {
        Ok(bytes) => WorkerResponse::Saved {
            request,
            bytes,
            incremental: false,
            redaction: None,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes a copy of `document` without encryption or restrictions (B6-01) to `file`, a handle like `save`'s.
fn decrypted_copy(
    document: &PdfDocument,
    request: RequestId,
    file: FileHandle,
    password: &str,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.decrypted_copy(password, &mut file) {
        Ok(bytes) => WorkerResponse::Saved {
            request,
            bytes,
            incremental: false,
            redaction: None,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes a copy of `document` with `watermark` on its pages (B3-04) to `file`, a handle like
/// `save`'s. A picture watermark's PNG is checked as a stamp's is before anything is decoded.
fn watermark_copy(
    document: &PdfDocument,
    request: RequestId,
    file: FileHandle,
    watermark: &Watermark,
    picture: Option<&[u8]>,
) -> WorkerResponse {
    if let Some(png) = picture
        && (png.len() > MAX_STAMP_PNG_BYTES || stamp_png_size(png).is_err())
    {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "not a stamp picture",
        );
    }
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.watermark_copy(watermark, picture, &mut file) {
        Ok(bytes) => WorkerResponse::Saved {
            request,
            bytes,
            incremental: false,
            redaction: None,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes a copy of `document` with page marks (B3-16) to `file`, a handle like `save`'s.
fn page_marks_copy(
    document: &PdfDocument,
    request: RequestId,
    file: FileHandle,
    marks: &ipc_contract::worker::WorkerPageMarks,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.page_marks_copy(marks, &mut file) {
        Ok(bytes) => WorkerResponse::Saved {
            request,
            bytes,
            incremental: false,
            redaction: None,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes the compressed copy of `document` (B3-01) to `file`, a handle like `save`'s.
fn compressed_copy(
    document: &PdfDocument,
    request: RequestId,
    file: FileHandle,
    quality: ImageQuality,
    max_side: Option<u32>,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.compressed_copy(quality, max_side, &mut file) {
        Ok(copy) => WorkerResponse::Compressed {
            request,
            bytes: copy.bytes,
            before: copy.before,
            images: copy.report.images,
            changed: copy.report.changed,
            partial: copy.report.partial,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes the copy of `document` with invisible OCR text layers on scanned pages (B4-08, ADR 0028)
/// to `file`, a handle like `save`'s.
fn searchable_copy(document: &PdfDocument, request: RequestId, file: FileHandle) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.searchable_copy(&mut file) {
        Ok(copy) => WorkerResponse::Searchable {
            request,
            bytes: copy.bytes,
            added_pages: copy.added_pages,
            skipped: copy.skipped,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes the copy of `document` whose pictures carry nothing but themselves (B3-04) to `file`, a
/// handle like `save`'s.
fn exif_clean_copy(document: &PdfDocument, request: RequestId, file: FileHandle) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.exif_clean_copy(&mut file) {
        Ok(copy) => WorkerResponse::ExifCleaned {
            request,
            bytes: copy.bytes,
            pictures: copy.pictures,
            cleaned: copy.cleaned,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

fn privacy_copy(
    document: &PdfDocument,
    request: RequestId,
    file: FileHandle,
    id: &[u8; 16],
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.privacy_copy(id, &mut file) {
        Ok(bytes) => WorkerResponse::Saved {
            request,
            bytes,
            incremental: false,
            redaction: None,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

fn sanitized_copy(
    document: &PdfDocument,
    request: RequestId,
    file: FileHandle,
    id: &[u8; 16],
    options: SanitizeOptions,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.sanitized_copy(id, options, &mut file) {
        Ok((bytes, report)) => WorkerResponse::Sanitized {
            request,
            bytes,
            report,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes the pages `pages` of `document` as a Word document (B3-02) to `file`, a handle like
/// `save`'s.
fn export_docx(
    document: &PdfDocument,
    request: RequestId,
    pages: &[u32],
    keep_layout: bool,
    file: FileHandle,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.docx(pages, keep_layout, &mut file) {
        Ok(bytes) => WorkerResponse::Saved {
            request,
            bytes,
            incremental: false,
            redaction: None,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Makes a PDF of the files `sources` are handles to (B3-03) and writes it to `file`, a handle like
/// `save`'s. One source is in memory at a time.
fn create_pdf(request: RequestId, sources: &[CreateSource], file: FileHandle) -> WorkerResponse {
    if sources.is_empty() || sources.len() > MAX_CREATE_SOURCES {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "no files, or too many",
        );
    }
    let mut builder = PdfBuilder::new();
    for source in sources {
        let bytes = match read_limited(handle::take_file(source.file), MAX_SOURCE_BYTES as u64) {
            Ok(bytes) => bytes,
            Err(response) => return response(request),
        };
        if let Err(engine) = builder.add(&bytes, source.kind) {
            return engine_error(request, &engine, WorkerErrorCode::Internal);
        }
    }
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match builder.finish(&mut file) {
        Ok(created) => WorkerResponse::Created {
            request,
            bytes: created.bytes,
            pages: created.pages,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Decodes one untrusted scanned image into a clean single-page PDF and PNG thumbnail
/// (B7-07, #689, ADR 0031).
fn scan_add_page(request: RequestId, bytes: &[u8], dpi: Option<(u32, u32)>) -> WorkerResponse {
    if bytes.is_empty() {
        return error(request, WorkerErrorCode::Corrupted, "empty scanned image");
    }
    if bytes.len() > MAX_SCAN_PAGE_BYTES {
        return error(
            request,
            WorkerErrorCode::LimitExceeded,
            "scanned image exceeds limit",
        );
    }
    match build_scan_page(bytes, dpi) {
        Ok(prepared) => WorkerResponse::ScanPageAdded {
            request,
            pdf_bytes: prepared.pdf_bytes,
            width_pt: prepared.width_pt,
            height_pt: prepared.height_pt,
            thumbnail_png: prepared.thumbnail_png,
            thumbnail_width: prepared.thumbnail_width,
            thumbnail_height: prepared.thumbnail_height,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
    }
}

/// Appends one prepared scanned page PDF into this worker's in-progress output document
/// (B7-07, #689, ADR 0031).
fn scan_append_page(
    target: &mut Option<ScanPdfAssembler>,
    request: RequestId,
    first: bool,
    pdf_bytes: &[u8],
    rotation: Rotation,
) -> WorkerResponse {
    if first {
        *target = Some(ScanPdfAssembler::new());
    }
    let Some(assembler) = target.as_mut() else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "no active scanned PDF assembly",
        );
    };
    match assembler.append(pdf_bytes, rotation) {
        Ok(pages) => WorkerResponse::ScanPageAppended { request, pages },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
    }
}

/// Writes the assembled scanned PDF to `file` (write-only handle) without `/Info` or metadata,
/// then drops the in-progress document (B7-07, #689, ADR 0031).
fn scan_write_pdf(
    target: &mut Option<ScanPdfAssembler>,
    request: RequestId,
    file: FileHandle,
) -> WorkerResponse {
    let Some(assembler) = target.take() else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "no active scanned PDF assembly",
        );
    };
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match assembler.finish(&mut file) {
        Ok(created) => WorkerResponse::ScanPdfWritten {
            request,
            bytes: created.bytes,
            pages: created.pages,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Assembles the scanned pages into in-memory PDF bytes (<= `MAX_SOURCE_BYTES`) without `/Info`
/// or metadata, then drops the in-progress document (B7-07, #689, ADR 0031).
fn scan_build_source(target: &mut Option<ScanPdfAssembler>, request: RequestId) -> WorkerResponse {
    let Some(assembler) = target.take() else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "no active scanned PDF assembly",
        );
    };
    match assembler.finish_source() {
        Ok((bytes, pages)) => WorkerResponse::ScanSourceBuilt {
            request,
            bytes,
            pages,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Writes the pages `pages` of `document` as a document of their own (B2-06) to `file`, a handle
/// like `save`'s.
fn save_pages(
    document: &PdfDocument,
    request: RequestId,
    pages: &[u32],
    file: FileHandle,
) -> WorkerResponse {
    let Some(mut file) = handle::take_file(file) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    match document.pages_copy(pages, &mut file) {
        Ok(bytes) => WorkerResponse::Saved {
            request,
            bytes,
            incremental: false,
            redaction: None,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

/// Makes the plain copy of the PDF in `file`, whose pages are to go into a document (B2-06);
/// `password` is wiped when this returns.
fn prepare_source(
    request: RequestId,
    file: FileHandle,
    password: Option<Password>,
) -> WorkerResponse {
    let bytes = match read_limited(handle::take_file(file), MAX_SOURCE_BYTES as u64) {
        Ok(bytes) => bytes,
        Err(response) => return response(request),
    };
    match PdfDocument::prepare_source(&bytes, password.as_ref().map(Password::as_str)) {
        Ok(source) => WorkerResponse::Source {
            request,
            bytes: source.bytes,
            pages: source.pages,
            security: source.security,
            has_layers: source.has_layers,
            text_boxes: source.text_boxes,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
    }
}

/// One prepared source PDF kept in the merge worker's memory (B5-03, ADR 0032).
struct KeptMergeSource {
    bytes: Vec<u8>,
    pages: u32,
    outline: DocumentOutline,
}

/// One source already appended into the in-progress merged document.
struct AppendedSource {
    source: MergeSourceId,
    start_page: u32,
    pages: u32,
}

/// In-progress multi-file merge document held across `MergeAppend` requests until `MergeWrite`.
struct MergeTarget {
    doc: PdfDocument,
    appended: Vec<AppendedSource>,
}

fn merge_add_source(
    merge_sources: &mut HashMap<MergeSourceId, KeptMergeSource>,
    request: RequestId,
    source: MergeSourceId,
    file: FileHandle,
    password: Option<Password>,
) -> WorkerResponse {
    let file = handle::take_file(file);
    if merge_sources.contains_key(&source) {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "duplicate merge source id",
        );
    }
    if merge_sources.len() >= MAX_MERGE_SOURCES {
        return error(
            request,
            WorkerErrorCode::LimitExceeded,
            "too many merge sources",
        );
    }
    let bytes = match read_limited(file, MAX_SOURCE_BYTES as u64) {
        Ok(bytes) => bytes,
        Err(response) => return response(request),
    };
    let prepared =
        match PdfDocument::prepare_merge_source(&bytes, password.as_ref().map(Password::as_str)) {
            Ok(prepared) => prepared,
            Err(engine) => return engine_error(request, &engine, WorkerErrorCode::Corrupted),
        };
    let kept_bytes: usize = merge_sources.values().map(|s| s.bytes.len()).sum();
    if kept_bytes
        .checked_add(prepared.source.bytes.len())
        .is_none_or(|total| total > MAX_SOURCES_BYTES)
    {
        return error(
            request,
            WorkerErrorCode::LimitExceeded,
            "total merge source copies exceed limit",
        );
    }
    let outline_items = u32::try_from(prepared.outline.entries.len()).unwrap_or(MAX_OUTLINE_ITEMS);
    let outline_max_depth = prepared
        .outline
        .entries
        .iter()
        .map(|entry| entry.depth)
        .max()
        .unwrap_or(0);
    let outline_truncated = prepared.outline.truncated;
    let pages = prepared.source.pages;
    let has_layers = prepared.source.has_layers;
    let text_boxes = prepared.source.text_boxes;
    merge_sources.insert(
        source,
        KeptMergeSource {
            bytes: prepared.source.bytes,
            pages,
            outline: prepared.outline,
        },
    );
    WorkerResponse::MergeSourceAdded {
        request,
        pages,
        outline_items,
        outline_max_depth,
        outline_truncated,
        encrypted: prepared.encrypted,
        signed: prepared.signed,
        has_identifier: prepared.has_identifier,
        has_layers,
        text_boxes,
    }
}

fn merge_remove_source(
    merge_sources: &mut HashMap<MergeSourceId, KeptMergeSource>,
    merge_target: &mut Option<MergeTarget>,
    request: RequestId,
    source: MergeSourceId,
) -> WorkerResponse {
    *merge_target = None;
    if merge_sources.remove(&source).is_some() {
        WorkerResponse::MergeSourceRemoved { request }
    } else {
        error(
            request,
            WorkerErrorCode::InvalidRequest,
            "unknown merge source",
        )
    }
}

fn merge_append(
    merge_sources: &HashMap<MergeSourceId, KeptMergeSource>,
    merge_target: &mut Option<MergeTarget>,
    request: RequestId,
    source: MergeSourceId,
    first: bool,
    text_boxes: &[InsertedTextBox],
) -> WorkerResponse {
    let Some(kept) = merge_sources.get(&source) else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "unknown merge source",
        );
    };
    if text_boxes.len() > MAX_SOURCE_TEXT_BOXES as usize {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "too many text boxes",
        );
    }
    for tb in text_boxes {
        if tb.validate().is_err() || tb.page >= kept.pages {
            return error(
                request,
                WorkerErrorCode::InvalidRequest,
                "invalid inserted text box",
            );
        }
    }
    if first {
        match PdfDocument::new_blank() {
            Ok(doc) => {
                *merge_target = Some(MergeTarget {
                    doc,
                    appended: Vec::new(),
                });
            }
            Err(engine) => return engine_error(request, &engine, WorkerErrorCode::Internal),
        }
    }
    let Some(target) = merge_target.as_mut() else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "no merge in progress",
        );
    };
    if target.appended.len() >= MAX_MERGE_SOURCES {
        *merge_target = None;
        return error(
            request,
            WorkerErrorCode::LimitExceeded,
            "too many merge sources",
        );
    }
    let start_page = match target.doc.page_count() {
        Ok(pages) => pages,
        Err(engine) => {
            *merge_target = None;
            return engine_error(request, &engine, WorkerErrorCode::Internal);
        }
    };
    if let Err(engine) = target.doc.insert_pages(start_page, &kept.bytes, text_boxes) {
        *merge_target = None;
        return engine_error(request, &engine, WorkerErrorCode::Internal);
    }
    let total_pages = match target.doc.page_count() {
        Ok(pages) => pages,
        Err(engine) => {
            *merge_target = None;
            return engine_error(request, &engine, WorkerErrorCode::Internal);
        }
    };
    target.appended.push(AppendedSource {
        source,
        start_page,
        pages: kept.pages,
    });
    WorkerResponse::MergeAppended {
        request,
        pages: total_pages,
    }
}

fn merge_write(
    merge_sources: &HashMap<MergeSourceId, KeptMergeSource>,
    merge_target: &mut Option<MergeTarget>,
    request: RequestId,
    titles: Option<Vec<String>>,
    untitled: &str,
    identifier: Option<[u8; 16]>,
    file: FileHandle,
) -> WorkerResponse {
    let file = handle::take_file(file);
    let Some(mut target) = merge_target.take() else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "no merge in progress",
        );
    };
    if target.appended.is_empty() {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "no pages appended to merge",
        );
    }
    let untitled = clean_display_text(untitled, MAX_TEXT_BYTES as usize);
    if untitled.is_empty() {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "blank untitled fallback",
        );
    }
    let include_source_bookmark = titles.is_some();
    let cleaned_titles: Vec<String> = match titles {
        Some(titles) => {
            if titles.len() != target.appended.len() {
                return error(
                    request,
                    WorkerErrorCode::InvalidRequest,
                    "bookmark title count mismatch",
                );
            }
            let mut out = Vec::with_capacity(titles.len());
            for title in &titles {
                let clean = clean_display_text(title, MAX_TEXT_BYTES as usize);
                if clean.is_empty() {
                    return error(
                        request,
                        WorkerErrorCode::InvalidRequest,
                        "blank bookmark title",
                    );
                }
                out.push(clean);
            }
            out
        }
        None => Vec::new(),
    };
    let mut outline_inputs = Vec::with_capacity(target.appended.len());
    for (idx, appended) in target.appended.iter().enumerate() {
        let Some(kept) = merge_sources.get(&appended.source) else {
            return error(
                request,
                WorkerErrorCode::InvalidRequest,
                "unknown merge source",
            );
        };
        outline_inputs.push(SourceOutlineInput {
            title: cleaned_titles.get(idx).map_or("", String::as_str),
            start_page: appended.start_page,
            page_count: appended.pages,
            outline: &kept.outline,
        });
    }
    let entries = build_merged_outline(&outline_inputs, include_source_bookmark, &untitled);
    if let Err(engine) = target.doc.write_outline(&entries) {
        return engine_error(request, &engine, WorkerErrorCode::Internal);
    }
    let Some(mut file) = file else {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "invalid file handle",
        );
    };
    let pages = match target.doc.page_count() {
        Ok(pages) => pages,
        Err(engine) => return engine_error(request, &engine, WorkerErrorCode::Internal),
    };
    match target.doc.write_merged(identifier.as_ref(), &mut file) {
        Ok(bytes) => WorkerResponse::MergeWritten {
            request,
            bytes,
            pages,
        },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Internal),
    }
}

type ErrorFor = fn(RequestId) -> WorkerResponse;

fn read_limited(file: Option<File>, limit: u64) -> Result<Vec<u8>, ErrorFor> {
    let Some(file) = file else {
        return Err(|request| {
            error(
                request,
                WorkerErrorCode::InvalidRequest,
                "invalid file handle",
            )
        });
    };
    let hint = file.metadata().ok().map(|m| m.len());
    read_limited_from(file, hint, limit)
}

fn read_limited_from<R: Read>(
    reader: R,
    hint: Option<u64>,
    limit: u64,
) -> Result<Vec<u8>, ErrorFor> {
    if hint.is_some_and(|hint_len| hint_len > limit) {
        return Err(|request| error(request, WorkerErrorCode::LimitExceeded, "file too large"));
    }

    let mut bytes = Vec::new();
    if let Some(hint_len) = hint {
        let reserve_len = usize::try_from(hint_len).unwrap_or(usize::MAX);
        if bytes.try_reserve_exact(reserve_len).is_err() {
            return Err(|request| error(request, WorkerErrorCode::LimitExceeded, "file too large"));
        }
    }

    if reader.take(limit + 1).read_to_end(&mut bytes).is_err() {
        return Err(|request| {
            error(
                request,
                WorkerErrorCode::Unreadable,
                "could not read the file",
            )
        });
    }

    if bytes.len() as u64 > limit {
        return Err(|request| error(request, WorkerErrorCode::LimitExceeded, "file too large"));
    }

    if hint.is_none() || bytes.capacity().saturating_sub(bytes.len()) > 4096 {
        bytes.shrink_to_fit();
    }

    Ok(bytes)
}

/// The document's outline as the contract carries it: titles cleaned for display, page targets
/// checked against the page count, everything else classified as a web link or a blocked action.
fn outline(document: &PdfDocument) -> Result<OutlineResult, EngineError> {
    let page_count = document.page_count()?;
    let outline = document.outline(MAX_OUTLINE_ITEMS as usize, MAX_OUTLINE_DEPTH)?;
    let items = outline
        .entries
        .into_iter()
        .map(|entry| OutlineItem {
            id: entry.id,
            title: clean_display_text(&entry.title, MAX_TEXT_BYTES as usize),
            depth: entry.depth,
            target: contract_target(entry.target, page_count),
        })
        .collect();
    Ok(OutlineResult {
        items,
        truncated: outline.truncated,
    })
}

/// The links of a page. A link that points nowhere (a missing page, for example) is left out:
/// there is nothing to click.
fn page_links(document: &PdfDocument, page_index: u32) -> Result<Vec<PageLink>, EngineError> {
    let page_count = document.page_count()?;
    let entries = document.page_links(page_index, MAX_LINKS_PER_PAGE as usize)?;
    let links = entries
        .into_iter()
        .filter_map(|entry| {
            let [x0, y0, x1, y1] = entry.rect;
            let target = contract_target(entry.target, page_count)?;
            Some((Rect { x0, y0, x1, y1 }, target))
        })
        .enumerate()
        .map(|(index, (rect, target))| PageLink {
            id: LinkId {
                page_index,
                index: u32::try_from(index).unwrap_or(u32::MAX),
            },
            rect,
            target,
        })
        .collect();
    Ok(links)
}

use crate::engine::links::contract_target;

fn engine_error_code(engine: &EngineError, other: WorkerErrorCode) -> WorkerErrorCode {
    match engine {
        EngineError::NotPdf => WorkerErrorCode::NotPdf,
        EngineError::Encrypted => WorkerErrorCode::Encrypted,
        EngineError::WrongPassword => WorkerErrorCode::WrongPassword,
        EngineError::UnsupportedEncryption => WorkerErrorCode::UnsupportedEncryption,
        EngineError::PageOutOfRange(_) => WorkerErrorCode::PageOutOfRange,
        EngineError::NoArea => WorkerErrorCode::Corrupted,
        EngineError::NotAllowed(_) => WorkerErrorCode::NotAllowed,
        EngineError::Font(refusal) => WorkerErrorCode::Font(*refusal),
        EngineError::UnsupportedText => WorkerErrorCode::UnsupportedText,
        EngineError::PictureNotCleaned => WorkerErrorCode::PictureNotCleaned,
        EngineError::InvalidScale
        | EngineError::InvalidRotation
        | EngineError::InvalidRegion
        | EngineError::InvalidLayerIndex(_)
        | EngineError::InvalidEdit(_)
        | EngineError::InvalidPicture(_)
        | EngineError::NoPageLeft
        | EngineError::EncryptedCopy => WorkerErrorCode::InvalidRequest,
        EngineError::CorruptedPageTree
        | EngineError::CorruptedPageLabels
        | EngineError::InvalidSource(_)
        | EngineError::NotAppendable
        | EngineError::SanitizeCheckFailed => WorkerErrorCode::Corrupted,
        EngineError::Signed => WorkerErrorCode::Signed,
        EngineError::Damaged => WorkerErrorCode::Damaged,
        EngineError::TooLarge { .. }
        | EngineError::TooComplex
        | EngineError::TooManyPages
        | EngineError::SubsetTooLarge
        | EngineError::PictureTooLarge
        | EngineError::OutputTooLarge => WorkerErrorCode::LimitExceeded,
        EngineError::Write(error) => match error.kind() {
            std::io::ErrorKind::StorageFull => WorkerErrorCode::DiskFull,
            std::io::ErrorKind::FileTooLarge => WorkerErrorCode::LimitExceeded,
            _ => WorkerErrorCode::Unwritable,
        },
        EngineError::AlreadyWritten => WorkerErrorCode::ReopenFirst,
        EngineError::Encode(_) | EngineError::EditNotVerified(_) => WorkerErrorCode::Internal,
        EngineError::MuPdf(_) => other,
    }
}

fn render_error_code(engine: &EngineError) -> WorkerErrorCode {
    match engine {
        EngineError::MuPdf(mupdf::Error::MuPdf(e)) => {
            #[allow(clippy::unnecessary_cast)]
            if e.code == mupdf_sys::FZ_ERROR_ARGUMENT as i32
                || e.code == mupdf_sys::FZ_ERROR_FORMAT as i32
                || e.code == mupdf_sys::FZ_ERROR_SYNTAX as i32
            {
                WorkerErrorCode::Corrupted
            } else if e.code == mupdf_sys::FZ_ERROR_LIMIT as i32 {
                // The page needs more than MuPDF allows, such as a tiling pattern that could
                // not be painted within the render timeout (#550). Not our own error (#552).
                WorkerErrorCode::LimitExceeded
            } else {
                WorkerErrorCode::Internal
            }
        }
        EngineError::MuPdf(_) => WorkerErrorCode::Internal,
        other => engine_error_code(other, WorkerErrorCode::Internal),
    }
}

fn render_engine_error(request: RequestId, engine: &EngineError) -> WorkerResponse {
    let code = render_error_code(engine);
    error(request, code, &engine.to_string())
}

fn engine_error(
    request: RequestId,
    engine: &EngineError,
    other: WorkerErrorCode,
) -> WorkerResponse {
    let code = engine_error_code(engine, other);
    error(request, code, &engine.to_string())
}

fn error(request: RequestId, code: WorkerErrorCode, detail: &str) -> WorkerResponse {
    let mut detail = detail.to_owned();
    let limit = MAX_ERROR_MESSAGE_BYTES as usize;
    if detail.len() > limit {
        let mut cut = limit;
        while !detail.is_char_boundary(cut) {
            cut -= 1;
        }
        detail.truncate(cut);
    }
    WorkerResponse::Error {
        request: Some(request),
        error: WorkerError {
            code,
            detail,
            password_key: None,
        },
    }
}

/// The document asks for a password and none was given: the error says so, and where a
/// password the user remembered for this file is looked up (ADR 0017).
fn password_needed(request: RequestId, bytes: &[u8]) -> WorkerResponse {
    WorkerResponse::Error {
        request: Some(request),
        error: WorkerError {
            code: WorkerErrorCode::Encrypted,
            detail: EngineError::Encrypted.to_string(),
            password_key: password_key::of(bytes),
        },
    }
}

/// Loads the language data of a request (B2-10). The main process checked it; so does the worker,
/// since Tesseract does not defend itself against data that is not.
fn ocr_load(
    ocr: &mut OcrWorker,
    request: RequestId,
    language: &str,
    data: Vec<u8>,
) -> WorkerResponse {
    if !is_language_name(language) || check_language_data(&data).is_err() {
        return error(
            request,
            WorkerErrorCode::InvalidRequest,
            "not the data of a language",
        );
    }
    match ocr.load(language, data) {
        Ok(()) => WorkerResponse::OcrLoaded { request },
        Err(OcrError::LanguageData) => error(
            request,
            WorkerErrorCode::InvalidRequest,
            "the recogniser refused the language data",
        ),
        Err(other) => error(request, WorkerErrorCode::Internal, &other.to_string()),
    }
}

/// Looks at one page and queues it for recognising if it is a scan (B2-10). The page is drawn
/// here, in the request loop, and read on the recogniser's thread.
fn ocr_page(
    ocr: &OcrWorker,
    document: &mut PdfDocument,
    request: RequestId,
    doc: DocumentId,
    page_index: u32,
    max_millis: u32,
) -> WorkerResponse {
    let state = (|| -> Result<OcrPageState, EngineError> {
        match document.ocr_known(page_index)? {
            OcrKnown::Recognised => return Ok(OcrPageState::Recognised),
            OcrKnown::NotScan => return Ok(OcrPageState::NotScan),
            OcrKnown::Waiting => return Ok(OcrPageState::Queued),
            OcrKnown::Failed => return Ok(OcrPageState::Failed),
            OcrKnown::Unknown => {}
        }
        // Most pages are no scans, and need no language to say so: that is looked at first.
        if !document.ocr_is_scan(page_index)? {
            return Ok(OcrPageState::NotScan);
        }
        if ocr.language().is_none() {
            return Ok(OcrPageState::NoLanguage);
        }
        if !ocr.has_room() {
            return Ok(OcrPageState::Full);
        }
        let (picture, geometry, page_key) = document.ocr_picture(page_index)?;
        let job = Job {
            doc,
            epoch: document.ocr_epoch(),
            page_key,
            picture,
            geometry,
            time: Duration::from_millis(u64::from(max_millis.clamp(1, MAX_OCR_PAGE_MILLIS))),
        };
        Ok(match ocr.enqueue(job) {
            Ok(()) => {
                document.ocr_waiting(page_key);
                OcrPageState::Queued
            }
            Err(_) => OcrPageState::Full,
        })
    })();
    match state {
        Ok(state) => WorkerResponse::OcrChecked { request, state },
        Err(engine) => engine_error(request, &engine, WorkerErrorCode::Corrupted),
    }
}

/// The pages the recogniser finished since the last poll: their text is kept with the document,
/// and the answer says which pages and how it went.
fn ocr_poll(
    ocr: &OcrWorker,
    documents: &mut HashMap<DocumentId, PdfDocument>,
    request: RequestId,
) -> WorkerResponse {
    let (done, waiting) = ocr.take_finished();
    let mut finished = Vec::new();
    for item in done {
        let Some(document) = documents.get_mut(&item.doc) else {
            continue;
        };
        let (page, outcome) = match item.outcome {
            Ok(page) => {
                let chars = page
                    .text
                    .lines
                    .iter()
                    .map(|line| line.edges.len().saturating_sub(1))
                    .sum::<usize>();
                let chars = u32::try_from(chars).unwrap_or(u32::MAX);
                (Some(page), OcrOutcome::Recognised { chars })
            }
            Err(OcrError::Stopped) => (None, OcrOutcome::TimedOut),
            Err(_) => (None, OcrOutcome::Failed),
        };
        let timed_out = matches!(outcome, OcrOutcome::TimedOut);
        if let Some(page_index) =
            document.ocr_finish_with_reason(item.page_key, item.epoch, page, timed_out)
        {
            finished.push(OcrFinished {
                doc: item.doc,
                page_index,
                outcome,
            });
        }
    }
    WorkerResponse::OcrPolled {
        request,
        finished,
        waiting: u32::try_from(waiting).unwrap_or(u32::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use std::path::PathBuf;

    struct TempFile(PathBuf);
    impl TempFile {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("pdf-worker-test-{}-{name}", std::process::id()));
            Self(path)
        }
    }
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn check_error_code(result: Result<Vec<u8>, ErrorFor>, expected: WorkerErrorCode) {
        let response_fn = result.expect_err("expected error");
        let response = response_fn(RequestId(1));
        let WorkerResponse::Error { error, .. } = response else {
            panic!("expected WorkerResponse::Error, got {response:?}");
        };
        assert_eq!(error.code, expected);
    }

    #[test]
    fn buffer_capacity_does_not_exceed_non_power_of_two_file_size() {
        let temp = TempFile::new("read-sized-buffer.bin");
        let target_size = 3 * 1024 * 1024 + 1;
        let chunk_size = 251 * 256;
        let mut data = Vec::with_capacity(chunk_size);
        for i in 0..chunk_size {
            data.push((i % 251) as u8);
        }
        let mut file = File::create(&temp.0).unwrap();
        let mut written = 0;
        while written < target_size {
            let chunk_len = (target_size - written).min(data.len());
            file.write_all(&data[..chunk_len]).unwrap();
            written += chunk_len;
        }
        file.flush().unwrap();
        drop(file);

        let file = File::open(&temp.0).unwrap();
        let bytes = read_limited(Some(file), 16 * 1024 * 1024).expect("read failed");
        assert_eq!(bytes.len(), target_size);
        for (i, &b) in bytes.iter().enumerate() {
            assert_eq!(b, (i % 251) as u8);
        }
        assert_eq!(bytes.capacity(), target_size);
        assert!(
            bytes.capacity() <= bytes.len() + 4096,
            "capacity {} exceeds len {} + 4096",
            bytes.capacity(),
            bytes.len()
        );
    }

    #[test]
    fn hint_exceeding_limit_returns_limit_exceeded_without_reading() {
        struct Unreadable;
        impl Read for Unreadable {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                panic!("should not read when hint exceeds limit");
            }
        }
        let res = read_limited_from(Unreadable, Some(101), 100);
        check_error_code(res, WorkerErrorCode::LimitExceeded);
    }

    #[test]
    fn allocation_failure_returns_limit_exceeded() {
        let reader = Cursor::new(b"hello");
        // Requesting usize::MAX elements will fail try_reserve_exact due to capacity overflow.
        let res = read_limited_from(reader, Some(u64::MAX), u64::MAX);
        check_error_code(res, WorkerErrorCode::LimitExceeded);
    }

    #[test]
    fn unhinted_read_shrinks_to_fit() {
        let data = vec![42u8; 3 * 1024 * 1024 + 1];
        let reader = Cursor::new(data.clone());
        let bytes = read_limited_from(reader, None, 16 * 1024 * 1024).expect("read failed");
        assert_eq!(bytes, data);
        assert!(
            bytes.capacity() <= bytes.len() + 4096,
            "capacity {} exceeds len {} + 4096",
            bytes.capacity(),
            bytes.len()
        );
    }

    #[test]
    fn read_less_than_hint_shrinks_excess_capacity() {
        let reader = Cursor::new(b"small content".to_vec());
        let bytes =
            read_limited_from(reader, Some(1024 * 1024), 16 * 1024 * 1024).expect("read failed");
        assert_eq!(&bytes[..], b"small content");
        assert!(
            bytes.capacity() <= bytes.len() + 4096,
            "capacity {} exceeds len {} + 4096",
            bytes.capacity(),
            bytes.len()
        );
    }

    #[test]
    fn read_more_than_hint_succeeds_within_limit() {
        let reader = Cursor::new(vec![7u8; 100]);
        let bytes = read_limited_from(reader, Some(10), 1000).expect("read failed");
        assert_eq!(bytes.len(), 100);
    }

    #[test]
    fn read_more_than_hint_fails_when_exceeding_limit() {
        let reader = Cursor::new(vec![7u8; 100]);
        let res = read_limited_from(reader, Some(10), 50);
        check_error_code(res, WorkerErrorCode::LimitExceeded);
    }

    #[test]
    fn empty_file_succeeds() {
        let temp = TempFile::new("empty.bin");
        File::create(&temp.0).unwrap();
        let file = File::open(&temp.0).unwrap();
        let bytes = read_limited(Some(file), 100).expect("read failed");
        assert!(bytes.is_empty());
        assert!(bytes.capacity() <= 4096);
    }

    #[test]
    fn exact_limit_succeeds() {
        let temp = TempFile::new("exact-limit.bin");
        let mut file = File::create(&temp.0).unwrap();
        file.write_all(&[1, 2, 3, 4, 5]).unwrap();
        file.flush().unwrap();
        drop(file);

        let file = File::open(&temp.0).unwrap();
        let bytes = read_limited(Some(file), 5).expect("read failed");
        assert_eq!(bytes, vec![1, 2, 3, 4, 5]);
        assert_eq!(bytes.capacity(), 5);
    }

    #[test]
    fn limit_plus_one_fails() {
        let temp = TempFile::new("limit-plus-one.bin");
        let mut file = File::create(&temp.0).unwrap();
        file.write_all(&[1, 2, 3, 4, 5, 6]).unwrap();
        file.flush().unwrap();
        drop(file);

        let file = File::open(&temp.0).unwrap();
        let res = read_limited(Some(file), 5);
        check_error_code(res, WorkerErrorCode::LimitExceeded);
    }

    #[test]
    fn none_file_handle_returns_invalid_request() {
        let res = read_limited(None, 100);
        check_error_code(res, WorkerErrorCode::InvalidRequest);
    }

    #[test]
    #[allow(clippy::unnecessary_cast)]
    fn render_error_code_mapping_for_mupdf_and_engine_errors() {
        use mupdf::error::MuPdfError;

        let cases = [
            (mupdf_sys::FZ_ERROR_NONE as i32, WorkerErrorCode::Internal),
            (
                mupdf_sys::FZ_ERROR_GENERIC as i32,
                WorkerErrorCode::Internal,
            ),
            (mupdf_sys::FZ_ERROR_SYSTEM as i32, WorkerErrorCode::Internal),
            (
                mupdf_sys::FZ_ERROR_LIBRARY as i32,
                WorkerErrorCode::Internal,
            ),
            (
                mupdf_sys::FZ_ERROR_ARGUMENT as i32,
                WorkerErrorCode::Corrupted,
            ),
            (
                mupdf_sys::FZ_ERROR_LIMIT as i32,
                WorkerErrorCode::LimitExceeded,
            ),
            (
                mupdf_sys::FZ_ERROR_UNSUPPORTED as i32,
                WorkerErrorCode::Internal,
            ),
            (
                mupdf_sys::FZ_ERROR_FORMAT as i32,
                WorkerErrorCode::Corrupted,
            ),
            (
                mupdf_sys::FZ_ERROR_SYNTAX as i32,
                WorkerErrorCode::Corrupted,
            ),
            (
                mupdf_sys::FZ_ERROR_TRYLATER as i32,
                WorkerErrorCode::Internal,
            ),
            (mupdf_sys::FZ_ERROR_ABORT as i32, WorkerErrorCode::Internal),
            (
                mupdf_sys::FZ_ERROR_REPAIRED as i32,
                WorkerErrorCode::Internal,
            ),
        ];

        for i in 0..=11 {
            assert_eq!(cases[i as usize].0, i);
        }

        for (code, expected) in cases {
            let engine = EngineError::MuPdf(mupdf::Error::MuPdf(MuPdfError {
                code,
                message: format!("test error for code {code}"),
            }));
            assert_eq!(
                render_error_code(&engine),
                expected,
                "code {code} expected {expected:?}"
            );
        }

        let non_mupdf = EngineError::MuPdf(mupdf::Error::InvalidUtf8);
        assert_eq!(render_error_code(&non_mupdf), WorkerErrorCode::Internal);

        let too_large = EngineError::TooLarge {
            width: 1000,
            height: 1000,
        };
        assert_eq!(
            render_error_code(&too_large),
            WorkerErrorCode::LimitExceeded
        );
    }

    #[test]
    fn old_number_is_reported_only_when_naming_an_object_on_a_written_document() {
        use ipc_contract::types::Point;

        let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/benign/single-page.pdf");
        let bytes = std::fs::read(&corpus).expect("read sample");
        let mut doc = PdfDocument::from_bytes(&bytes).expect("open");

        let add_note = |text: &str| WorkerEdit::AddNote {
            page: 0,
            at: Point { x: 50.0, y: 50.0 },
            text: text.to_owned(),
            author: None,
        };

        // Not stale: adding and deleting an annotation both report `old_number = false`.
        assert!(!apply(&mut doc, &add_note("before")).expect("add note"));
        let first = doc.page_annotations(0).expect("annots")[0].id;
        assert!(
            !apply(
                &mut doc,
                &WorkerEdit::DeleteAnnotation {
                    page: 0,
                    annotation: first,
                }
            )
            .expect("delete")
        );

        // Add a note and write the document out so it becomes `stale`.
        assert!(!apply(&mut doc, &add_note("saved")).expect("add note"));
        let mut saved = Vec::new();
        doc.save(&mut saved).expect("save");
        assert!(doc.is_stale());

        // On a stale document: adding a note (names nothing) reports `false`; renaming/deleting
        // by object number reports `true`.
        assert!(!apply(&mut doc, &add_note("after")).expect("add note on stale"));
        let id = doc.page_annotations(0).expect("annots")[0].id;
        assert!(
            apply(
                &mut doc,
                &WorkerEdit::SetNoteText {
                    page: 0,
                    annotation: id,
                    text: "changed".to_owned(),
                }
            )
            .expect("edit note on stale")
        );
    }

    #[cfg(windows)]
    #[test]
    fn serve_reports_old_number_on_stale_edit_and_false_on_revert_and_reopen() {
        use std::os::windows::io::IntoRawHandle;

        use ipc_contract::types::Point;

        let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus/benign/single-page.pdf");
        let open_file = File::open(&corpus).expect("open sample");
        let save_temp = TempFile::new("serve-old-number-save.pdf");
        let save_file = File::create(&save_temp.0).expect("create temp");
        let doc = DocumentId(1);
        let add_note = |text: &str| WorkerEdit::AddNote {
            page: 0,
            at: Point { x: 50.0, y: 50.0 },
            text: text.to_owned(),
            author: None,
        };

        // First session: open, add note, save (marks stale), ask annotations to get id.
        let mut requests = Vec::new();
        let mut push = |req: &WorkerRequest| frame::send(&mut requests, req).unwrap();
        push(&WorkerRequest::Open {
            request: RequestId(1),
            doc,
            file: FileHandle(open_file.into_raw_handle() as u64),
            password: None,
        });
        push(&WorkerRequest::Edit {
            request: RequestId(2),
            doc,
            edit: add_note("one"),
        });
        push(&WorkerRequest::Save {
            request: RequestId(3),
            doc,
            file: FileHandle(save_file.into_raw_handle() as u64),
        });
        push(&WorkerRequest::GetPageAnnotations {
            request: RequestId(4),
            doc,
            page_index: 0,
        });
        push(&WorkerRequest::Shutdown);

        let mut output = Vec::new();
        serve(Cursor::new(requests), &mut output).unwrap();
        let mut out = Cursor::new(output);
        let mut note_id = None;
        while let Some(resp) = frame::receive::<_, WorkerResponse>(&mut out).unwrap() {
            match resp {
                WorkerResponse::Edited {
                    request: RequestId(2),
                    old_number,
                    redo_differs,
                    ..
                } => {
                    assert!(!old_number);
                    assert!(!redo_differs);
                }
                WorkerResponse::PageAnnotations { annotations, .. } => {
                    note_id = Some(annotations[0].id);
                }
                _ => {}
            }
        }
        let note_id = note_id.expect("note id");

        // Second session: open, add note, save (stale), hit ReopenFirst, then edit on stale doc
        // (add -> false, delete -> true), then Reopen -> false, then Revert -> false.
        let open_file2 = File::open(&corpus).expect("open sample");
        let save_temp2 = TempFile::new("serve-old-number-save2.pdf");
        let save_file2 = File::create(&save_temp2.0).expect("create temp");
        let delete = WorkerEdit::DeleteAnnotation {
            page: 0,
            annotation: note_id,
        };
        let mut requests = Vec::new();
        let mut push = |req: &WorkerRequest| frame::send(&mut requests, req).unwrap();
        push(&WorkerRequest::Open {
            request: RequestId(1),
            doc,
            file: FileHandle(open_file2.into_raw_handle() as u64),
            password: None,
        });
        push(&WorkerRequest::Edit {
            request: RequestId(2),
            doc,
            edit: add_note("one"),
        });
        push(&WorkerRequest::Save {
            request: RequestId(3),
            doc,
            file: FileHandle(save_file2.into_raw_handle() as u64),
        });
        // First edit after save asks ReopenFirst.
        push(&WorkerRequest::Edit {
            request: RequestId(4),
            doc,
            edit: add_note("two"),
        });
        // Retried without Reopen: runs on stale document; adding names nothing -> false.
        push(&WorkerRequest::Edit {
            request: RequestId(5),
            doc,
            edit: add_note("two"),
        });
        // Deleting names an annotation on the stale document -> old_number = true.
        push(&WorkerRequest::Edit {
            request: RequestId(6),
            doc,
            edit: delete.clone(),
        });
        // Reopen with all edits -> old_number = false.
        push(&WorkerRequest::Reopen {
            request: RequestId(7),
            doc,
            edits: vec![add_note("one"), add_note("two"), delete],
            password: None,
        });
        // Revert to the first edit -> old_number = false.
        push(&WorkerRequest::Revert {
            request: RequestId(8),
            doc,
            edits: vec![add_note("one")],
            password: None,
        });
        push(&WorkerRequest::Shutdown);

        let mut output = Vec::new();
        serve(Cursor::new(requests), &mut output).unwrap();
        let mut out = Cursor::new(output);
        let mut seen = Vec::new();
        while let Some(resp) = frame::receive::<_, WorkerResponse>(&mut out).unwrap() {
            match resp {
                WorkerResponse::Error {
                    request: Some(RequestId(4)),
                    error,
                } => {
                    assert_eq!(error.code, WorkerErrorCode::ReopenFirst);
                    seen.push(4);
                }
                WorkerResponse::Edited {
                    request: RequestId(5),
                    old_number,
                    ..
                } => {
                    assert!(!old_number);
                    seen.push(5);
                }
                WorkerResponse::Edited {
                    request: RequestId(6),
                    old_number,
                    ..
                } => {
                    assert!(old_number);
                    seen.push(6);
                }
                WorkerResponse::Edited {
                    request: RequestId(7),
                    old_number,
                    ..
                } => {
                    assert!(!old_number);
                    seen.push(7);
                }
                WorkerResponse::Edited {
                    request: RequestId(8),
                    old_number,
                    ..
                } => {
                    assert!(!old_number);
                    seen.push(8);
                }
                _ => {}
            }
        }
        assert_eq!(seen, [4, 5, 6, 7, 8]);
    }
}
