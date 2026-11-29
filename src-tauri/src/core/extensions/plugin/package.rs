//! A plugin package directory: the descriptor `plugin.json` the build
//! exports from the library (`lc-plugin-host --describe`), the library and
//! translations in `locales/<locale>.toml`.
//!
//! The descriptor lets the UI show analyzers and record types before the
//! first run and pins what the library may report: every handshake compares
//! the descriptor the library reports in `plugin.hello` with the package's
//! ([`PluginDefinition::verify_hello`]), so a package whose library and
//! descriptor drifted apart is refused instead of writing records under a
//! schema nobody reviewed. It also carries the icons compiled into the
//! library — the plugin's and one per record type — which every package must
//! have.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use lovelycarve_plugin::{protocol::Hello, schema::RecordSchema, wire::PROTOCOL_VERSION};

use super::{
    fingerprint::fingerprint_directory,
    manifest::{legacy_package_message, LEGACY_MANIFEST_FILE},
    PluginError, PluginManifest, Result,
};

pub use super::manifest::MANIFEST_FILE;
pub const LOCALES_DIRECTORY: &str = "locales";
/// The package's guide, shown with its details.
pub const README_FILE: &str = "README.md";

/// Largest locale file and README read.
const MAX_METADATA_FILE: u64 = 4 * 1024 * 1024;
/// Windows editors and PowerShell often start UTF-8 files with it.
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";
const MAX_LOCALE_KEY: usize = 256;
const MAX_LOCALE_TEXT: usize = 4096;

/// Translations by locale (`en`), each by stable key (`record.linux.user`).
pub type Locales = BTreeMap<String, BTreeMap<String, String>>;

/// A discovered package.
#[derive(Clone, Debug)]
pub struct PluginDefinition {
    pub directory: PathBuf,
    pub manifest: PluginManifest,
    pub locales: Arc<Locales>,
    /// Installed by the user (can be uninstalled), not bundled.
    pub removable: bool,
    /// Display-only content hash, computed on first request instead of during
    /// app startup. Shared across clones so it is computed at most once.
    fingerprint: Arc<OnceLock<String>>,
}

/// Whether `directory` holds a package, current or from before SDK 0.4.
pub fn is_package_directory(directory: &Path) -> bool {
    directory.join(MANIFEST_FILE).is_file() || directory.join(LEGACY_MANIFEST_FILE).is_file()
}

impl PluginDefinition {
    /// Loads the package in `directory`.
    pub fn load(directory: &Path, removable: bool) -> Result<Self> {
        let path = directory.join(MANIFEST_FILE);
        if !path.is_file() && directory.join(LEGACY_MANIFEST_FILE).is_file() {
            return Err(PluginError::Manifest(format!(
                "{}: {}",
                directory.display(),
                legacy_package_message()
            )));
        }
        Ok(Self {
            directory: directory.to_owned(),
            manifest: PluginManifest::load(&path)?,
            locales: Arc::new(read_locales(directory)?),
            removable,
            fingerprint: Arc::default(),
        })
    }

    /// A definition without package files (tests).
    pub fn from_manifest(directory: PathBuf, manifest: PluginManifest) -> Self {
        Self {
            directory,
            manifest,
            locales: Arc::default(),
            removable: false,
            fingerprint: Arc::default(),
        }
    }

    pub fn id(&self) -> &str {
        &self.manifest.id
    }

    /// The record types the package's analyzers emit.
    pub fn record_schemas(&self) -> &[RecordSchema] {
        &self.manifest.records
    }

    /// The plugin's icon (an SVG document).
    pub fn icon(&self) -> &str {
        &self.manifest.icon
    }

    /// Directory content fingerprint for display. Blocking (walks and hashes
    /// the package directory on first call). A directory that cannot be
    /// fingerprinted reports `unavailable: <reason>` rather than hiding the
    /// plugin.
    pub fn fingerprint(&self) -> String {
        self.fingerprint
            .get_or_init(|| match fingerprint_directory(&self.directory) {
                Ok(fingerprint) => fingerprint,
                Err(error) => {
                    tracing::debug!(
                        plugin_id = %self.manifest.id,
                        "plugin fingerprint unavailable: {error}"
                    );
                    format!("unavailable: {error}")
                }
            })
            .clone()
    }

    /// Whether the package ships a `README.md`.
    pub fn has_readme(&self) -> bool {
        self.directory.join(README_FILE).is_file()
    }

    /// The package's `README.md`, if it has one. Blocking.
    pub fn readme(&self) -> Result<Option<String>> {
        let path = self.directory.join(README_FILE);
        let Some(bytes) = read_bounded(&path)? else {
            return Ok(None);
        };
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| PluginError::Manifest(format!("{} is not UTF-8", path.display())))
    }

    /// The SHA-256 of the library file for this platform. Blocking.
    pub fn library_sha256(&self) -> Result<String> {
        let library = self.manifest.library_path(&self.directory);
        Ok(super::package_archive::digest_file(&library)?.sha256)
    }

    /// Checks a library's `plugin.hello` against the package's descriptor.
    pub fn verify_hello(&self, hello: &Hello) -> Result<()> {
        let mismatch = |message: String| Err(PluginError::Handshake(message));
        if hello.protocol != PROTOCOL_VERSION {
            return mismatch(format!(
                "the loader speaks protocol {}; LovelyCarve speaks {PROTOCOL_VERSION}",
                hello.protocol
            ));
        }
        let descriptor = &hello.descriptor;
        if descriptor.id != self.manifest.id {
            return mismatch(format!(
                "the package is {} but its library reports {}",
                self.manifest.id, descriptor.id
            ));
        }
        if let Err(message) = descriptor.validate() {
            return mismatch(format!("the library's descriptor is invalid: {message}"));
        }
        if descriptor.compute_hash() != self.manifest.hash {
            return mismatch(format!(
                "the library's descriptor differs from the package's {MANIFEST_FILE}; \
                 rebuild the package"
            ));
        }
        Ok(())
    }
}

fn read_locales(directory: &Path) -> Result<Locales> {
    let mut locales = Locales::new();
    let root = directory.join(LOCALES_DIRECTORY);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(locales),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("toml") {
            continue;
        }
        let Some(locale) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if !valid_locale(locale) {
            return Err(PluginError::Manifest(format!(
                "{}: locale files are named like en.toml or zh-CN.toml",
                path.display()
            )));
        }
        let Some(bytes) = read_bounded(&path)? else {
            continue;
        };
        let text = std::str::from_utf8(bytes.trim_prefix(UTF8_BOM))
            .map_err(|_| PluginError::Manifest(format!("{} is not UTF-8", path.display())))?;
        let table: toml::Table = toml::from_str(text)
            .map_err(|error| PluginError::Manifest(format!("{}: {error}", path.display())))?;
        let mut catalog = BTreeMap::new();
        for (key, value) in table {
            let toml::Value::String(text) = value else {
                return Err(PluginError::Manifest(format!(
                    "{}: {key} must be a string",
                    path.display()
                )));
            };
            if key.len() > MAX_LOCALE_KEY || text.len() > MAX_LOCALE_TEXT {
                return Err(PluginError::Manifest(format!(
                    "{}: {key} is too long",
                    path.display()
                )));
            }
            catalog.insert(key, text);
        }
        locales.insert(locale.to_owned(), catalog);
    }
    Ok(locales)
}

/// `en`, `zh-CN`, `pt-BR`.
fn valid_locale(locale: &str) -> bool {
    let mut parts = locale.split('-');
    let language = parts.next().unwrap_or_default();
    let region = parts.next();
    parts.next().is_none()
        && (2..=3).contains(&language.len())
        && language.bytes().all(|byte| byte.is_ascii_lowercase())
        && region.is_none_or(|region| {
            region.len() == 2 && region.bytes().all(|byte| byte.is_ascii_uppercase())
        })
}

fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if metadata.len() > MAX_METADATA_FILE {
        return Err(PluginError::Manifest(format!(
            "{} is larger than {MAX_METADATA_FILE} bytes",
            path.display()
        )));
    }
    Ok(Some(fs::read(path)?))
}

#[cfg(test)]
mod tests {
    use lovelycarve_plugin::descriptor::Descriptor;
    use serde_json::json;

    use super::super::manifest::test_descriptor;
    use super::*;

    fn descriptor_json() -> String {
        test_descriptor(json!({
            "id": "org.test.package",
            "name": "测试",
            "analyzers": [{"id": "scan", "target": "evidence"}],
        }))
    }

    fn write_package(directory: &Path, descriptor: &str) {
        fs::create_dir_all(directory.join(LOCALES_DIRECTORY)).expect("package");
        fs::write(directory.join(MANIFEST_FILE), descriptor).expect("descriptor");
        fs::write(
            directory.join(LOCALES_DIRECTORY).join("en.toml"),
            "\"analyzer.scan\" = \"Scan\"\n",
        )
        .expect("locale");
    }

    /// The library's own report: the descriptor without its library.
    fn hello(descriptor: &str) -> Hello {
        let mut descriptor: Descriptor = serde_json::from_str(descriptor).expect("descriptor");
        descriptor.library.clear();
        Hello {
            protocol: PROTOCOL_VERSION,
            descriptor,
        }
    }

    #[test]
    fn packages_carry_descriptor_and_locales_and_pin_the_library() {
        let directory = tempfile::tempdir().expect("package");
        let descriptor = descriptor_json();
        write_package(directory.path(), &descriptor);
        let definition = PluginDefinition::load(directory.path(), true).expect("package");
        assert_eq!(
            definition
                .record_schemas()
                .iter()
                .map(|schema| schema.record_type.as_str())
                .collect::<Vec<_>>(),
            vec!["test.scan"]
        );
        assert_eq!(definition.icon(), lovelycarve_plugin::icon::EXAMPLE_ICON);
        assert_eq!(definition.locales["en"]["analyzer.scan"], "Scan");
        definition
            .verify_hello(&hello(&descriptor))
            .expect("same library");

        let mut drifted = hello(&descriptor);
        drifted.descriptor.records[0].label = "改过".to_owned();
        drifted.descriptor.hash = drifted.descriptor.compute_hash();
        assert!(matches!(
            definition.verify_hello(&drifted),
            Err(PluginError::Handshake(message)) if message.contains(MANIFEST_FILE)
        ));
        let mut other = hello(&descriptor);
        other.descriptor.id = "org.test.other".to_owned();
        assert!(definition.verify_hello(&other).is_err());
        let mut forged = hello(&descriptor);
        forged.descriptor.hash = "fnv1a64:0000000000000000".to_owned();
        assert!(definition.verify_hello(&forged).is_err());
        let mut old_loader = hello(&descriptor);
        old_loader.protocol = 2;
        assert!(definition.verify_hello(&old_loader).is_err());
    }

    #[test]
    fn packages_built_before_sdk_0_4_explain_the_rebuild() {
        let directory = tempfile::tempdir().expect("package");
        fs::write(
            directory.path().join(LEGACY_MANIFEST_FILE),
            "id = \"org.test.old\"\nprotocol = 2\n",
        )
        .expect("manifest");
        assert!(is_package_directory(directory.path()));
        assert!(matches!(
            PluginDefinition::load(directory.path(), true),
            Err(PluginError::Manifest(message)) if message.contains("SDK 0.4")
        ));
    }

    #[test]
    fn byte_order_marks_in_descriptor_and_locales_are_ignored() {
        let descriptor = descriptor_json();
        let plain = tempfile::tempdir().expect("package");
        write_package(plain.path(), &descriptor);
        let marked = tempfile::tempdir().expect("package");
        write_package(marked.path(), &descriptor);
        for file in [
            marked.path().join(MANIFEST_FILE),
            marked.path().join(LOCALES_DIRECTORY).join("en.toml"),
        ] {
            let mut bytes = UTF8_BOM.to_vec();
            bytes.extend(fs::read(&file).expect("read"));
            fs::write(&file, bytes).expect("write");
        }
        let expected = PluginDefinition::load(plain.path(), true).expect("package");
        let definition = PluginDefinition::load(marked.path(), true).expect("package with BOMs");
        assert_eq!(
            (&definition.manifest, &definition.locales),
            (&expected.manifest, &expected.locales)
        );
    }

    #[test]
    fn locale_names_are_language_tags() {
        assert!(valid_locale("en"));
        assert!(valid_locale("zh-CN"));
        assert!(!valid_locale("EN"));
        assert!(!valid_locale("zh_CN"));
        assert!(!valid_locale("../en"));
    }
}
