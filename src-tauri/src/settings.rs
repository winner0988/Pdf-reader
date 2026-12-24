//! The user's settings (B2-12): `settings.json` in the app's local data folder, next to the
//! recent files list (docs/architecture/local-data.md). Only the main process reads and writes
//! the file; the frontend gets and replaces the whole set through typed commands.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use ipc_contract::ocr::is_language_name;
use ipc_contract::types::{LanguagePreference, Settings, ThemePreference};
use ipc_contract::validate::{check_author_name, check_speech_rate, check_speech_voice_id};
use serde::{Deserialize, Deserializer, Serialize};

use crate::local_data;

/// The file in the data folder.
pub const FILE_NAME: &str = "settings.json";
/// A larger file was not written by the app: it is ignored.
const MAX_FILE_BYTES: u64 = 64 * 1024;
const VERSION: u32 = 1;

/// `settings.json`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Stored {
    version: u32,
    theme: ThemePreference,
    /// Added with the English interface (ADR 0029, #683): system (default), zh-TW, en.
    /// Missing or unrecognized values fall back to system.
    #[serde(default, deserialize_with = "deserialize_language")]
    language: LanguagePreference,
    record_recent_files: bool,
    /// Added with the recognising of scanned pages (B2-10): a file written before it lacks them.
    #[serde(default = "default_ocr_auto")]
    ocr_auto: bool,
    #[serde(default)]
    ocr_language: Option<String>,
    /// Added with the text index (B3-21, ADR 0026): off in a file written before it.
    #[serde(default)]
    text_index: bool,
    /// Added with read aloud (B6-14, #599): system default voice and 1.0x speed in older files.
    #[serde(default)]
    speech_voice_id: Option<String>,
    #[serde(default = "default_speech_rate")]
    speech_rate: f64,
    /// Added with annotation replies (B5-08, ADR 0035): empty string in older files.
    #[serde(default)]
    author_name: String,
    /// Added with remembering the last signing certificate (B9-04, ADR 0020): SHA-256 of the
    /// certificate DER in 64 lowercase hexadecimal digits, or `None`. Never sent to the frontend.
    #[serde(default)]
    last_signing_certificate: Option<String>,
}

fn deserialize_language<'de, D>(deserializer: D) -> Result<LanguagePreference, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(match opt.as_deref() {
        Some("zh-TW") => LanguagePreference::ZhTw,
        Some("en") => LanguagePreference::En,
        _ => LanguagePreference::System,
    })
}

fn default_ocr_auto() -> bool {
    Settings::default().ocr_auto
}

fn default_speech_rate() -> f64 {
    Settings::default().speech_rate
}

/// Whether `value` is a SHA-256 certificate fingerprint: 64 lowercase hexadecimal digits.
pub fn is_certificate_fingerprint(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[derive(Clone)]
struct SettingsState {
    settings: Settings,
    last_signing_certificate: Option<String>,
}

#[derive(Clone)]
pub struct SettingsStore {
    /// `settings.json`, or `None` when there is no data folder: then nothing is kept between runs.
    file: Option<PathBuf>,
    current: Arc<Mutex<SettingsState>>,
}

impl SettingsStore {
    /// Reads the settings now (the file is small, and the window needs its theme at once). A
    /// missing file, or one the app did not write, gives the defaults; the next change
    /// overwrites it.
    pub fn load(file: Option<PathBuf>) -> Self {
        let state = file
            .as_deref()
            .and_then(|file| local_data::read(file, MAX_FILE_BYTES))
            .and_then(|json| serde_json::from_slice::<Stored>(&json).ok())
            .filter(|stored| stored.version == VERSION)
            .map_or_else(
                || SettingsState {
                    settings: Settings::default(),
                    last_signing_certificate: None,
                },
                |stored| SettingsState {
                    settings: Settings {
                        theme: stored.theme,
                        language: stored.language,
                        record_recent_files: stored.record_recent_files,
                        ocr_auto: stored.ocr_auto,
                        // Only what could be a language's code is taken from a file.
                        ocr_language: stored.ocr_language.filter(|code| is_language_name(code)),
                        text_index: stored.text_index,
                        speech_voice_id: stored
                            .speech_voice_id
                            .filter(|id| check_speech_voice_id(id).is_ok()),
                        speech_rate: if check_speech_rate(stored.speech_rate).is_ok() {
                            stored.speech_rate
                        } else {
                            default_speech_rate()
                        },
                        author_name: if check_author_name(&stored.author_name).is_ok() {
                            stored.author_name.trim().to_owned()
                        } else {
                            String::new()
                        },
                    },
                    last_signing_certificate: stored
                        .last_signing_certificate
                        .filter(|fingerprint| is_certificate_fingerprint(fingerprint)),
                },
            );
        Self {
            file,
            current: Arc::new(Mutex::new(state)),
        }
    }

    pub fn get(&self) -> Settings {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .settings
            .clone()
    }

    /// The SHA-256 fingerprint (64 lowercase hex digits) of the store certificate used last, if
    /// remembered (B9-04, ADR 0020).
    pub fn last_signing_certificate(&self) -> Option<String> {
        self.current
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_signing_certificate
            .clone()
    }

    /// Replaces the settings. They apply at once, even if the file cannot be written; the error
    /// says they will not survive a restart.
    pub fn set(&self, mut settings: Settings) -> io::Result<()> {
        settings.author_name = settings.author_name.trim().to_owned();
        let mut state = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        state.settings = settings;
        write_stored(self.file.as_deref(), &state)
    }

    /// Updates or forgets the remembered store certificate fingerprint (B9-04, ADR 0020),
    /// keeping all user preferences intact.
    pub fn set_last_signing_certificate(&self, fingerprint: Option<String>) -> io::Result<()> {
        if let Some(fp) = &fingerprint
            && !is_certificate_fingerprint(fp)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid certificate fingerprint",
            ));
        }
        let mut state = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        state.last_signing_certificate = fingerprint;
        write_stored(self.file.as_deref(), &state)
    }
}

fn write_stored(file: Option<&std::path::Path>, state: &SettingsState) -> io::Result<()> {
    let Some(file) = file else {
        return Ok(());
    };
    let stored = Stored {
        version: VERSION,
        theme: state.settings.theme,
        language: state.settings.language,
        record_recent_files: state.settings.record_recent_files,
        ocr_auto: state.settings.ocr_auto,
        ocr_language: state.settings.ocr_language.clone(),
        text_index: state.settings.text_index,
        speech_voice_id: state.settings.speech_voice_id.clone(),
        speech_rate: state.settings.speech_rate,
        author_name: state.settings.author_name.clone(),
        last_signing_certificate: state.last_signing_certificate.clone(),
    };
    let json = serde_json::to_vec_pretty(&stored).map_err(io::Error::other)?;
    local_data::write(file, &json)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pdf-reader-settings-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn starts_from_the_defaults_and_keeps_changes_for_the_next_run() {
        let dir = folder("keep");
        let file = dir.join(FILE_NAME);
        let store = SettingsStore::load(Some(file.clone()));
        assert_eq!(store.get(), Settings::default());

        let dark = Settings {
            theme: ThemePreference::Dark,
            language: LanguagePreference::En,
            record_recent_files: false,
            ocr_auto: false,
            ocr_language: Some("chi_tra".to_owned()),
            text_index: true,
            speech_voice_id: Some("voice-tw".to_owned()),
            speech_rate: 1.25,
            author_name: "Alice".to_owned(),
        };
        store.set(dark.clone()).unwrap();
        assert_eq!(store.get(), dark);
        assert_eq!(SettingsStore::load(Some(file)).get(), dark);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_from_before_the_ocr_settings_gets_their_defaults() {
        let dir = folder("before-ocr");
        let file = dir.join(FILE_NAME);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            &file,
            r#"{"version": 1, "theme": "dark", "recordRecentFiles": false}"#,
        )
        .unwrap();
        let settings = SettingsStore::load(Some(file.clone())).get();
        assert_eq!(settings.theme, ThemePreference::Dark);
        assert_eq!(settings.language, LanguagePreference::System);
        assert!(!settings.record_recent_files);
        assert!(settings.ocr_auto);
        assert_eq!(settings.ocr_language, None);
        assert!(!settings.text_index);
        assert_eq!(settings.speech_voice_id, None);
        assert_eq!(settings.speech_rate, 1.0);
        assert_eq!(settings.author_name, "");

        // Language setting: recognized values are kept; unknown falls back to system.
        for (raw, expected) in [
            (r#""zh-TW""#, LanguagePreference::ZhTw),
            (r#""en""#, LanguagePreference::En),
            (r#""system""#, LanguagePreference::System),
            (r#""fr""#, LanguagePreference::System),
            (r#""unknown""#, LanguagePreference::System),
        ] {
            fs::write(
                &file,
                format!(r#"{{"version": 1, "theme": "dark", "language": {raw}, "recordRecentFiles": true}}"#),
            )
            .unwrap();
            let settings = SettingsStore::load(Some(file.clone())).get();
            assert_eq!(settings.language, expected);
        }

        // A language that is not a code is not taken.
        fs::write(
            &file,
            r#"{"version": 1, "theme": "dark", "recordRecentFiles": true, "ocrAuto": false, "ocrLanguage": "../eng"}"#,
        )
        .unwrap();
        let settings = SettingsStore::load(Some(file)).get();
        assert!(!settings.ocr_auto);
        assert_eq!(settings.ocr_language, None);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_the_app_did_not_write_gives_the_defaults() {
        let dir = folder("foreign");
        let file = dir.join(FILE_NAME);
        fs::create_dir_all(&dir).unwrap();
        for content in [
            "not json".to_owned(),
            r#"{"version": 2, "theme": "dark", "recordRecentFiles": false}"#.to_owned(),
            r#"{"version": 1, "theme": "dark", "recordRecentFiles": false, "extra": 1}"#.to_owned(),
            r#"{"version": 1, "theme": "sepia", "recordRecentFiles": false}"#.to_owned(),
            format!(
                r#"{{"version": 1, "theme": "dark", "recordRecentFiles": false, "x": "{}"}}"#,
                "a".repeat(70_000)
            ),
        ] {
            fs::write(&file, content).unwrap();
            assert_eq!(
                SettingsStore::load(Some(file.clone())).get(),
                Settings::default()
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn without_a_data_folder_the_settings_last_for_the_run() {
        let store = SettingsStore::load(None);
        let light = Settings {
            theme: ThemePreference::Light,
            ..Settings::default()
        };
        store.set(light.clone()).unwrap();
        assert_eq!(store.get(), light);
    }

    #[test]
    fn settings_handles_arbitrary_and_mutated_inputs_without_panic() {
        struct XorShift64(u64);
        impl XorShift64 {
            fn next_u64(&mut self) -> u64 {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                x
            }
            fn next_u8(&mut self) -> u8 {
                self.next_u64() as u8
            }
        }

        let dir = folder("fuzz-mutations");
        let file = dir.join(FILE_NAME);
        fs::create_dir_all(&dir).unwrap();

        let valid_samples: [&[u8]; 3] = [
            br#"{"version": 1, "theme": "dark", "recordRecentFiles": false, "ocrAuto": true, "ocrLanguage": "eng", "textIndex": false}"#,
            br#"{"version": 1, "theme": "light", "recordRecentFiles": true, "ocrAuto": false, "ocrLanguage": null, "textIndex": true}"#,
            br#"{"version": 1, "theme": "system", "recordRecentFiles": false}"#,
        ];

        for sample in valid_samples {
            // 1. Truncations of sample
            for len in 0..=sample.len() {
                fs::write(&file, &sample[..len]).unwrap();
                let settings = SettingsStore::load(Some(file.clone())).get();
                let _ = (
                    settings.theme,
                    settings.record_recent_files,
                    settings.ocr_auto,
                    settings.ocr_language,
                    settings.text_index,
                );
            }
            // 2. Single-byte mutations at each position
            for pos in 0..sample.len() {
                for mutated_byte in [0x00, 0x7f, 0xff, b'{', b'"', b'0', b':', b','] {
                    let mut mutated = sample.to_vec();
                    mutated[pos] = mutated_byte;
                    fs::write(&file, &mutated).unwrap();
                    let settings = SettingsStore::load(Some(file.clone())).get();
                    let _ = (
                        settings.theme,
                        settings.record_recent_files,
                        settings.ocr_auto,
                        settings.ocr_language,
                        settings.text_index,
                    );
                }
            }
        }

        // 3. Pseudo-random inputs with fixed seed
        let mut rng = XorShift64(0x123456789abcdef0);
        for _ in 0..300 {
            let len = (rng.next_u64() as usize) % 512;
            let mut buf = vec![0u8; len];
            for b in &mut buf {
                *b = rng.next_u8();
            }
            fs::write(&file, &buf).unwrap();
            let settings = SettingsStore::load(Some(file.clone())).get();
            let _ = (
                settings.theme,
                settings.record_recent_files,
                settings.ocr_auto,
                settings.ocr_language,
                settings.text_index,
            );
        }

        // 4. Over size limit (MAX_FILE_BYTES = 64 KiB)
        let oversized = vec![b'a'; (MAX_FILE_BYTES + 1024) as usize];
        fs::write(&file, &oversized).unwrap();
        assert_eq!(
            SettingsStore::load(Some(file.clone())).get(),
            Settings::default()
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn author_name_is_trimmed_validated_and_defaults_empty_when_invalid_on_disk() {
        let dir = folder("author-name");
        let file = dir.join(FILE_NAME);
        let store = SettingsStore::load(Some(file.clone()));

        // Whitespace-only is normalized to empty; surrounding whitespace is trimmed.
        let s = Settings {
            author_name: "   ".to_owned(),
            ..Default::default()
        };
        store.set(s).unwrap();
        assert_eq!(store.get().author_name, "");

        let s2 = Settings {
            author_name: "  王小明  ".to_owned(),
            ..Default::default()
        };
        store.set(s2).unwrap();
        assert_eq!(store.get().author_name, "王小明");
        assert_eq!(
            SettingsStore::load(Some(file.clone())).get().author_name,
            "王小明"
        );

        // Invalid author names on disk (over 64 chars, control char, invisible bidi char) fall back to "".
        let too_long = "a".repeat(65);
        for bad in [
            too_long,
            "Alice\nBob".to_owned(),
            "Alice\u{202E}Bob".to_owned(),
        ] {
            let json = serde_json::json!({
                "version": 1,
                "theme": "system",
                "recordRecentFiles": true,
                "authorName": bad,
            });
            fs::write(&file, serde_json::to_vec(&json).unwrap()).unwrap();
            assert_eq!(
                SettingsStore::load(Some(file.clone())).get().author_name,
                ""
            );
        }

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn last_signing_certificate_round_trips_rejects_invalid_and_keeps_only_fingerprint() {
        let dir = folder("last-signing-cert");
        let file = dir.join(FILE_NAME);
        let store = SettingsStore::load(Some(file.clone()));
        assert_eq!(store.last_signing_certificate(), None);

        let fp = "0123456789abcdef".repeat(4);
        store
            .set_last_signing_certificate(Some(fp.clone()))
            .unwrap();
        assert_eq!(
            store.last_signing_certificate().as_deref(),
            Some(fp.as_str())
        );

        // Replacing user settings preserves the remembered certificate fingerprint.
        store
            .set(Settings {
                theme: ThemePreference::Dark,
                author_name: "Alice".to_owned(),
                ..Default::default()
            })
            .unwrap();
        let reloaded = SettingsStore::load(Some(file.clone()));
        assert_eq!(reloaded.get().theme, ThemePreference::Dark);
        assert_eq!(reloaded.get().author_name, "Alice");
        assert_eq!(
            reloaded.last_signing_certificate().as_deref(),
            Some(fp.as_str())
        );

        // On disk, only the fingerprint field is stored; no subject, issuer, or expiry.
        let raw: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let obj = raw.as_object().unwrap();
        assert_eq!(
            obj.get("lastSigningCertificate").and_then(|v| v.as_str()),
            Some(fp.as_str())
        );
        assert!(!obj.contains_key("subject"));
        assert!(!obj.contains_key("issuer"));
        assert!(!obj.contains_key("expires"));

        // Invalid fingerprints passed to set_last_signing_certificate are rejected.
        for bad in [
            "",
            "0123",
            &"0123456789ABCDEF".repeat(4),
            &format!("{}g", "a".repeat(63)),
        ] {
            assert!(
                store
                    .set_last_signing_certificate(Some(bad.to_owned()))
                    .is_err()
            );
        }
        assert_eq!(
            store.last_signing_certificate().as_deref(),
            Some(fp.as_str())
        );

        // Forgetting clears the fingerprint and keeps other settings.
        store.set_last_signing_certificate(None).unwrap();
        let forgotten = SettingsStore::load(Some(file.clone()));
        assert_eq!(forgotten.last_signing_certificate(), None);
        assert_eq!(forgotten.get().theme, ThemePreference::Dark);

        // Invalid fingerprints on disk fall back to None while valid settings are still read.
        for bad in [
            String::new(),
            "a".repeat(63),
            "a".repeat(65),
            "A".repeat(64),
            format!("{}z", "0".repeat(63)),
        ] {
            let json = serde_json::json!({
                "version": 1,
                "theme": "light",
                "recordRecentFiles": false,
                "authorName": "Bob",
                "lastSigningCertificate": bad,
            });
            fs::write(&file, serde_json::to_vec(&json).unwrap()).unwrap();
            let loaded = SettingsStore::load(Some(file.clone()));
            assert_eq!(loaded.last_signing_certificate(), None, "bad={bad}");
            assert_eq!(loaded.get().theme, ThemePreference::Light);
            assert!(!loaded.get().record_recent_files);
            assert_eq!(loaded.get().author_name, "Bob");
        }

        let _ = fs::remove_dir_all(dir);
    }
}
