//! `pdf_worker`: the isolated PDF engine process (ADR 0008).
//!
//! This is the only crate that links MuPDF. The binary (`main.rs`) runs [`serve::serve`] on
//! stdin/stdout inside the sandbox; [`engine`] is the thin, safe wrapper around MuPDF,
//! [`scan`] looks for active content when a document opens, and [`search`] and [`text_layer`]
//! work on a page's text; [`ocr`] reads the text of pages that are only a picture.

mod compress;
mod crypt;
pub mod engine;
mod exif;
mod handle;
mod jpeg;
mod leftovers;
pub mod ocr;
pub mod ocr_worker;
mod owner_password;
pub mod password_key;
mod privacy;
pub mod scan;
mod scrub;
pub mod search;
pub mod serve;
mod signatures;
pub mod text_cache;
pub mod text_layer;
mod tiff;
mod unlink;
mod zip;
