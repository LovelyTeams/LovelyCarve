//! The package descriptor `plugin.json` as the host reads it.
//!
//! A plugin declares itself in code; its build writes that declaration next
//! to the library ([`lovelycarve_plugin::descriptor`]). The host validates
//! it with the same rules as the SDK, adds what only the host knows (its own
//! version, a semantic version) and keeps the descriptor hash, which every
//! handshake compares with the descriptor the library reports. Analyzer
//! targets are not checked against the systems the host identifies or the
//! kinds installed detectors find: a target nothing produces has no runs.

use std::{
    env::consts::{DLL_PREFIX, DLL_SUFFIX},
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

use lovelycarve_plugin::{
    descriptor::{
        validate_plugin_id, AnalyzerDescriptor, Descriptor, OptionDescriptor, OptionValue,
        PluginRequirement, ReadDescriptor, TargetPattern, Trigger, FORMAT,
    },
    detector::DetectorDescriptor,
    record::PROFILE_FACT,
    schema::RecordSchema,
};
use serde::{Deserialize, Serialize};

pub use lovelycarve_plugin::descriptor::{
    OptionKind, Permission as PluginPermission, DEFAULT_MEMORY, MAX_ATTRIBUTION, MAX_DESCRIPTION,
};
pub use lovelycarve_plugin::schema::Choice as OptionChoice;

use super::{PluginError, Result};

/// The descriptor's file name.
pub const MANIFEST_FILE: &str = lovelycarve_plugin::descriptor::FILE_NAME;
/// The manifest of packages built before SDK 0.4.
pub const LEGACY_MANIFEST_FILE: &str = "plugin.toml";
/// Largest descriptor read.
const MAX_MANIFEST_BYTES: u64 = 16 * 1024 * 1024;

/// A plugin id: 1–128 ASCII letters, digits, `.`, `-` or `_`.
pub fn is_valid_plugin_id(id: &str) -> bool {
    validate_plugin_id(id).is_ok()
}

/// Why a package built before SDK 0.4 is refused.
pub fn legacy_package_message() -> String {
    format!(
        "this package was built with SDK 0.3 or earlier ({LEGACY_MANIFEST_FILE}); \
         LovelyCarve reads {MANIFEST_FILE} packages only (rebuild the plugin with SDK 0.4, \
         see docs/PLUGIN_PROTOCOL.md)"
    )
}

/// How tasks of an analyzer are created: `auto` when evidence comes online
/// or the facts it requires are published, `manual` only by the user.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskTrigger {
    Auto,
    #[default]
    #[serde(alias = "manual")]
    Manually,
}

/// What one run of an analyzer looks at.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalyzerScope {
    /// One target chosen by id: an operating system the host identified
    /// (`os.linux`), or a target a detector found (`app.chrome`).
    Target,
    /// Every volume of an evidence item.
    Evidence,
    /// The files the user selected.
    Files,
}

impl AnalyzerScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Evidence => "evidence",
            Self::Files => "files",
        }
    }
}

/// A validated package descriptor (see the module docs).
#[derive(Clone, Debug, PartialEq)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    /// A semantic version, which orders installed and offered packages.
    pub version: String,
    pub description: Option<String>,
    pub publisher: Option<String>,
    pub license: Option<String>,
    /// The SDK the library was built with.
    pub sdk: String,
    /// A semantic version requirement on LovelyCarve.
    pub requires_host: Option<String>,
    /// Packages whose analyzers produce records this package reads.
    pub requires_plugins: Vec<PluginRequirement>,
    /// Host services the package calls (`sqlite@1`, …).
    pub requires_services: Vec<String>,
    /// The library inside the package directory (see [`Self::library_path`]);
    /// empty for a declarative package.
    pub library: String,
    /// A package without a library, run by the shared executor
    /// (`lovelycarve_plugin::declarative`).
    pub declarative: bool,
    pub memory: Option<String>,
    pub permissions: Vec<PluginPermission>,
    /// The plugin's icon, an SVG document compiled into its library.
    pub icon: String,
    pub analyzers: Vec<AnalyzerManifest>,
    /// Rules that find targets on the evidence
    /// ([`super::detect`]).
    pub detectors: Vec<DetectorDescriptor>,
    pub filesystems: Vec<FilesystemManifest>,
    /// Every record type the analyzers emit.
    pub records: Vec<RecordSchema>,
    /// [`Descriptor::compute_hash`] of the package's descriptor.
    pub hash: String,
}

/// One analyzer of a package.
#[derive(Clone, Debug, PartialEq)]
pub struct AnalyzerManifest {
    pub id: String,
    /// Default (Chinese) display name.
    pub name: String,
    /// The declared target (`os.linux`, `os.*`, `app.chrome`, `evidence`,
    /// `file`).
    pub target: String,
    pub scope: AnalyzerScope,
    pub trigger: TaskTrigger,
    /// Result tree category (`baseinfo`, …).
    pub category: String,
    /// The record types the analyzer emits (`profile.fact` included when it
    /// provides facts).
    pub emits: Vec<String>,
    /// Profile facts a successful run publishes.
    pub provides: Vec<String>,
    /// Profile facts an automatic run waits for.
    pub requires: Vec<String>,
    /// Records of other analyzers the analyzer reads.
    pub reads: Vec<ReadDescriptor>,
    /// Target and evidence scope: view path patterns the host resolves into
    /// the run's inputs (under a found target's root; evidence scope: under
    /// every volume).
    pub inputs: Vec<String>,
    /// Files scope: file name extensions the analyzer accepts.
    pub extensions: Vec<String>,
    /// Files scope: MIME types the analyzer accepts.
    pub mime_types: Vec<String>,
    /// Hidden from the default task list.
    pub internal: bool,
    /// At most one unfinished task per target.
    pub single_instance: bool,
    pub options: Vec<OptionManifest>,
}

/// An option shown before a run and passed in `run.start`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OptionManifest {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: OptionKind,
    pub label: String,
    pub choices: Vec<OptionChoice>,
    descriptor: OptionDescriptor,
}

/// A filesystem the library parses (frozen `fs.*` methods).
#[derive(Clone, Debug, PartialEq)]
pub struct FilesystemManifest {
    pub id: String,
    pub priority: i32,
}

impl PluginManifest {
    /// Reads `plugin.json`.
    pub fn load(path: &Path) -> Result<Self> {
        let metadata = fs::metadata(path)?;
        if metadata.len() > MAX_MANIFEST_BYTES {
            return Err(PluginError::Manifest(format!(
                "{} is larger than {MAX_MANIFEST_BYTES} bytes",
                path.display()
            )));
        }
        let text = fs::read_to_string(path)?;
        Self::parse(&text).map_err(|error| match error {
            PluginError::Manifest(message) => {
                PluginError::Manifest(format!("{}: {message}", path.display()))
            }
            error => error,
        })
    }

    /// Parses a descriptor. Its format and LovelyCarve requirement are read
    /// before the strict parse, so a package for a newer LovelyCarve says
    /// so instead of failing on a member this build does not know.
    pub fn parse(text: &str) -> Result<Self> {
        // Windows editors and PowerShell often start UTF-8 files with a BOM.
        let text = text.trim_start_matches('\u{feff}');
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|error| PluginError::Manifest(error.to_string()))?;
        match value.get("format").and_then(serde_json::Value::as_u64) {
            Some(format) if format > u64::from(FORMAT) => {
                return Err(PluginError::Manifest(format!(
                    "this package (descriptor format {format}) needs a newer LovelyCarve"
                )));
            }
            Some(format) if format < u64::from(FORMAT) => {
                return Err(PluginError::Manifest(legacy_package_message()));
            }
            Some(_) | None => {}
        }
        if let Some(requirement) = value
            .pointer("/requires/host")
            .and_then(serde_json::Value::as_str)
        {
            check_host_requirement(requirement)?;
        }
        let descriptor: Descriptor = serde_json::from_value(value)
            .map_err(|error| PluginError::Manifest(error.to_string()))?;
        Self::from_descriptor(descriptor)
    }

    /// Validates a descriptor (the SDK's rules plus the host's) and keeps
    /// what the host needs of it.
    pub fn from_descriptor(descriptor: Descriptor) -> Result<Self> {
        let invalid = |message: String| PluginError::Manifest(message);
        descriptor.validate().map_err(invalid)?;
        if let Err(error) = semver::Version::parse(&descriptor.version) {
            return Err(invalid(format!(
                "version {:?} is not a semantic version such as 1.2.0: {error}",
                descriptor.version
            )));
        }
        let declarative = descriptor.is_declarative();
        if !declarative && descriptor.library.trim().is_empty() {
            return Err(invalid("the descriptor names no library".to_owned()));
        }
        if descriptor.hash.is_empty() {
            return Err(invalid(
                "the descriptor carries no hash; rebuild the package".to_owned(),
            ));
        }
        if let Some(requirement) = &descriptor.requires.host {
            check_host_requirement(requirement)?;
        }
        for plugin in &descriptor.requires.plugins {
            semver::VersionReq::parse(&plugin.version).map_err(|error| {
                invalid(format!(
                    "requires.plugins {} {:?} is not a version requirement: {error}",
                    plugin.id, plugin.version
                ))
            })?;
        }
        let analyzers = descriptor
            .analyzers
            .iter()
            .map(|analyzer| {
                AnalyzerManifest::from_descriptor(analyzer)
                    .map_err(|message| invalid(format!("analyzer {}: {message}", analyzer.id)))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            hash: descriptor.hash.clone(),
            id: descriptor.id,
            name: descriptor.name,
            version: descriptor.version,
            description: descriptor.description,
            publisher: descriptor.publisher,
            license: descriptor.license,
            sdk: descriptor.sdk,
            requires_host: descriptor.requires.host,
            requires_plugins: descriptor.requires.plugins,
            requires_services: descriptor.requires.services,
            library: descriptor.library,
            declarative,
            memory: descriptor.memory,
            permissions: descriptor.permissions,
            icon: descriptor.icon,
            analyzers,
            detectors: descriptor.detectors,
            filesystems: descriptor
                .filesystems
                .into_iter()
                .map(|filesystem| FilesystemManifest {
                    id: filesystem.id,
                    priority: filesystem.priority,
                })
                .collect(),
            records: descriptor.records,
        })
    }

    /// The version, parsed (descriptors are validated when they load).
    pub fn semantic_version(&self) -> Result<semver::Version> {
        semver::Version::parse(&self.version)
            .map_err(|error| PluginError::Manifest(format!("version {:?}: {error}", self.version)))
    }

    /// The plugin process memory limit in bytes.
    pub fn memory_limit(&self) -> Result<u64> {
        let Some(text) = &self.memory else {
            return Ok(DEFAULT_MEMORY);
        };
        lovelycarve_plugin::descriptor::parse_size(text)
            .filter(|bytes| {
                (lovelycarve_plugin::descriptor::MIN_MEMORY
                    ..=lovelycarve_plugin::descriptor::MAX_MEMORY)
                    .contains(bytes)
            })
            .ok_or_else(|| {
                PluginError::Manifest(format!(
                    "memory {text:?} must be a size between 64MiB and 64GiB"
                ))
            })
    }

    /// The plugin library inside `plugin_directory`; the shared executor for
    /// a declarative package.
    pub fn library_path(&self, plugin_directory: &Path) -> PathBuf {
        if self.declarative {
            return super::connection::declarative_executor();
        }
        let relative = Path::new(&self.library);
        let has_library_extension =
            relative
                .extension()
                .and_then(OsStr::to_str)
                .is_some_and(|extension| {
                    ["dll", "so", "dylib"]
                        .iter()
                        .any(|known| extension.eq_ignore_ascii_case(known))
                });
        if has_library_extension {
            return plugin_directory.join(relative);
        }
        let file_name = relative
            .file_name()
            .map(|name| format!("{DLL_PREFIX}{}{DLL_SUFFIX}", name.to_string_lossy()))
            .unwrap_or_default();
        plugin_directory.join(relative.with_file_name(file_name))
    }

    pub fn analyzer(&self, id: &str) -> Option<&AnalyzerManifest> {
        self.analyzers.iter().find(|analyzer| analyzer.id == id)
    }

    pub fn record(&self, record_type: &str) -> Option<&RecordSchema> {
        self.records
            .iter()
            .find(|schema| schema.record_type == record_type)
    }

    /// The schemas of the record types `analyzer` emits, in its declared
    /// order.
    pub fn emitted_schemas(&self, analyzer: &AnalyzerManifest) -> Vec<RecordSchema> {
        analyzer
            .emits
            .iter()
            .filter_map(|record_type| self.record(record_type).cloned())
            .collect()
    }
}

/// `requirement` (a semantic version requirement) holds for this build.
fn check_host_requirement(requirement: &str) -> Result<()> {
    let parsed = semver::VersionReq::parse(requirement).map_err(|error| {
        PluginError::Manifest(format!(
            "requires.host {requirement:?} is not a version requirement: {error}"
        ))
    })?;
    let current = semver::Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|error| PluginError::Manifest(error.to_string()))?;
    if parsed.matches(&current) {
        Ok(())
    } else {
        Err(PluginError::Manifest(format!(
            "this package needs LovelyCarve {requirement}; this is {current}"
        )))
    }
}

impl AnalyzerManifest {
    fn from_descriptor(analyzer: &AnalyzerDescriptor) -> std::result::Result<Self, String> {
        // Any kind is accepted: an `os.<family>` no system reports, or a
        // kind no installed detector finds, simply never has a target.
        let scope = match analyzer.target_pattern()? {
            TargetPattern::Evidence => AnalyzerScope::Evidence,
            TargetPattern::File => AnalyzerScope::Files,
            TargetPattern::Kind { .. } => AnalyzerScope::Target,
        };
        Ok(Self {
            id: analyzer.id.clone(),
            name: analyzer.label.clone(),
            target: analyzer.target.clone(),
            scope,
            trigger: match analyzer.trigger {
                Trigger::Manual => TaskTrigger::Manually,
                Trigger::Auto => TaskTrigger::Auto,
            },
            category: analyzer.category.clone(),
            emits: analyzer.emits.clone(),
            provides: analyzer.provides.clone(),
            requires: analyzer.requires.clone(),
            reads: analyzer.reads.clone(),
            inputs: analyzer.inputs.clone(),
            extensions: analyzer.extensions.clone(),
            mime_types: analyzer.mime_types.clone(),
            internal: analyzer.internal,
            single_instance: analyzer.single_instance,
            options: analyzer
                .options
                .iter()
                .map(|option| OptionManifest {
                    id: option.id.clone(),
                    kind: option.kind,
                    label: option.label.clone(),
                    choices: option.choices.clone(),
                    descriptor: option.clone(),
                })
                .collect(),
        })
    }

    /// Whether this analyzer runs on targets of `kind` (`os.linux`,
    /// `app.chrome`).
    pub fn applies_to(&self, kind: &str) -> bool {
        TargetPattern::parse(&self.target).is_ok_and(|pattern| pattern.matches(kind))
    }

    /// Whether a files-scope analyzer accepts a file by name or MIME type.
    pub fn accepts_file(&self, name: &str, mime: Option<&str>) -> bool {
        if self.extensions.is_empty() && self.mime_types.is_empty() {
            return true;
        }
        let extension = Path::new(name)
            .extension()
            .and_then(OsStr::to_str)
            .map(str::to_ascii_lowercase);
        extension.is_some_and(|extension| self.extensions.contains(&extension))
            || mime.is_some_and(|mime| {
                self.mime_types
                    .iter()
                    .any(|accepted| accepted.eq_ignore_ascii_case(mime))
            })
    }

    /// The record types the analyzer emits as results (profile facts left
    /// out).
    pub fn result_types(&self) -> impl Iterator<Item = &str> {
        self.emits
            .iter()
            .map(String::as_str)
            .filter(|record_type| *record_type != PROFILE_FACT)
    }
}

impl OptionManifest {
    /// The value a run gets when the user picked none, as JSON.
    pub fn default_json(&self) -> serde_json::Value {
        option_json(&self.descriptor.default_value())
    }

    /// Checks a value the user picked.
    pub fn check(&self, value: &serde_json::Value) -> std::result::Result<(), String> {
        let picked = match value {
            serde_json::Value::Bool(flag) => Some(OptionValue::Flag(*flag)),
            serde_json::Value::String(text) => Some(OptionValue::Text(text.clone())),
            serde_json::Value::Array(items) => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .map(OptionValue::List),
            serde_json::Value::Null
            | serde_json::Value::Number(_)
            | serde_json::Value::Object(_) => None,
        };
        if picked.is_some_and(|picked| self.descriptor.accepts(&picked)) {
            Ok(())
        } else {
            Err(format!("option {} has an invalid value", self.id))
        }
    }
}

fn option_json(value: &OptionValue) -> serde_json::Value {
    match value {
        OptionValue::Flag(flag) => serde_json::Value::Bool(*flag),
        OptionValue::Text(text) => serde_json::Value::String(text.clone()),
        OptionValue::List(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| serde_json::Value::String(item.clone()))
                .collect(),
        ),
    }
}

/// A complete descriptor for tests: `body` holds the members that matter
/// (analyzers with `id`, `target` and whatever the test needs); the rest is
/// filled in — labels, an emitted record type per analyzer that declares
/// none, the records and icons those need, the hash.
#[cfg(test)]
pub(crate) fn test_descriptor(body: serde_json::Value) -> String {
    try_test_descriptor(body).expect("test descriptor")
}

/// [`test_descriptor`], or why `body` does not make a descriptor.
#[cfg(test)]
pub(crate) fn try_test_descriptor(body: serde_json::Value) -> std::result::Result<String, String> {
    use lovelycarve_plugin::{icon::EXAMPLE_ICON, schema::FieldKind, FieldSchema};

    let mut body = body;
    let object = body
        .as_object_mut()
        .ok_or_else(|| "a descriptor is an object".to_owned())?;
    for (key, value) in [
        ("format", serde_json::json!(FORMAT)),
        ("id", serde_json::json!("org.test.plugin")),
        ("version", serde_json::json!("1.0.0")),
        ("sdk", serde_json::json!(lovelycarve_plugin::SDK_VERSION)),
        ("library", serde_json::json!("test")),
        ("icon", serde_json::json!(EXAMPLE_ICON)),
    ] {
        object.entry(key).or_insert(value);
    }
    let id = object["id"].as_str().unwrap_or_default().to_owned();
    object.entry("name").or_insert(serde_json::json!(id));
    let mut records: Vec<RecordSchema> = match object.get("records").cloned() {
        Some(records) => serde_json::from_value(records).map_err(|error| error.to_string())?,
        None => Vec::new(),
    };
    if let Some(serde_json::Value::Array(analyzers)) = object.get_mut("analyzers") {
        for analyzer in analyzers {
            let analyzer = analyzer
                .as_object_mut()
                .ok_or_else(|| "an analyzer is an object".to_owned())?;
            let analyzer_id = analyzer["id"].as_str().unwrap_or_default().to_owned();
            analyzer
                .entry("label")
                .or_insert(serde_json::json!(analyzer_id));
            let mut emits: Vec<String> = match analyzer.get("emits").cloned() {
                Some(emits) => serde_json::from_value(emits).map_err(|error| error.to_string())?,
                None => vec![format!(
                    "test.{}",
                    analyzer_id.to_ascii_lowercase().replace('-', "_")
                )],
            };
            if analyzer
                .get("provides")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|facts| !facts.is_empty())
                && !emits.iter().any(|kind| kind == PROFILE_FACT)
            {
                emits.push(PROFILE_FACT.to_owned());
            }
            for record_type in &emits {
                if records
                    .iter()
                    .any(|schema| schema.record_type == *record_type)
                {
                    continue;
                }
                records.push(if record_type == PROFILE_FACT {
                    RecordSchema::new(PROFILE_FACT, "检材画像")
                        .title("{key}")
                        .field(FieldSchema::new("key", "键", FieldKind::Text).key())
                        .field(FieldSchema::new("value", "值", FieldKind::Json))
                        .field(FieldSchema::new("system", "系统", FieldKind::Text))
                } else {
                    RecordSchema::new(record_type.as_str(), "测试记录")
                        .icon(EXAMPLE_ICON)
                        .field(FieldSchema::new("name", "名称", FieldKind::Text).key())
                });
            }
            analyzer.insert("emits".to_owned(), serde_json::json!(emits));
        }
    }
    object.insert(
        "records".to_owned(),
        serde_json::to_value(&records).map_err(|error| error.to_string())?,
    );
    let mut descriptor: Descriptor =
        serde_json::from_value(body).map_err(|error| error.to_string())?;
    descriptor.hash = descriptor.compute_hash();
    serde_json::to_string_pretty(&descriptor).map_err(|error| error.to_string())
}

/// [`test_descriptor`] parsed.
#[cfg(test)]
pub(crate) fn test_manifest(body: serde_json::Value) -> PluginManifest {
    PluginManifest::parse(&test_descriptor(body)).expect("test manifest")
}

#[cfg(test)]
mod tests;
