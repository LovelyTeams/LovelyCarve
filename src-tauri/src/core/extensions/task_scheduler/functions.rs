//! Registry of schedulable functions.
//!
//! Each plugin analyzer defines a function named `<plugin id>/<analyzer>`. `plugin.json` declares
//! its target type, evidence or file scope, trigger, internal and singleton flags, emitted record
//! types, options, and provided or required profile facts. Filesystem capabilities are detected
//! lazily outside task scheduling.

use std::collections::HashMap;

use lovelycarve_plugin::descriptor::{PluginRequirement, ReadField, ReadScope, TargetPattern};
use serde::Serialize;

use super::model::TaskParams;
use super::{SchedError, SchedResult};
use crate::core::extensions::plugin::{AnalyzerScope, OptionKind, PluginDefinition, TaskTrigger};

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedFunction {
    /// `<plugin id>/<analyzer>`。
    pub function: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub plugin_version: String,
    pub analyzer: String,
    pub display_name: String,
    /// Results tree category, such as `baseinfo` or `vehicle`.
    pub type_name: String,
    /// Declared target, such as `os.linux`, `os.*`, `app.chrome`, `evidence`, or `file`.
    pub target: String,
    pub scope: AnalyzerScope,
    pub trigger: TaskTrigger,
    pub internal: bool,
    pub single_instance: bool,
    /// Emitted record types. Profile facts are tracked separately.
    pub emits: Vec<String>,
    /// Profile facts published by a successful run.
    pub provides: Vec<String>,
    /// Profile facts required before an automatic run.
    pub requires: Vec<String>,
    /// File extensions and MIME types accepted by file scope.
    pub extensions: Vec<String>,
    pub mime_types: Vec<String>,
    /// Input path patterns for target and evidence scopes.
    pub inputs: Vec<String>,
    pub options: Vec<FunctionOption>,
    /// Records read from other analyzers. See `read_graph`.
    pub reads: Vec<FunctionRead>,
    /// Features implemented by emitted record types, such as `message` or `account`.
    pub traits: Vec<String>,
    /// Reason scheduling is unavailable: no producer, incompatible fields, or a cycle.
    pub unavailable: Option<String>,
}

/// One read declaration, with a record type or `@feature`, fields used, and compatible producers in
/// the registry.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FunctionRead {
    pub source: String,
    pub optional: bool,
    pub scope: ReadScope,
    pub fields: Vec<ReadField>,
    pub provided_by: Option<PluginRequirement>,
    /// Producer function name.
    pub producers: Vec<String>,
}

/// One option that can be set before running, with a JSON default.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FunctionOption {
    pub id: String,
    pub kind: OptionKind,
    pub label: String,
    pub choices: Vec<FunctionChoice>,
    pub default: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FunctionChoice {
    pub id: String,
    pub label: String,
}

impl SchedFunction {
    /// Create a task at evidence startup for automatic functions that do not require facts.
    pub fn is_auto_root(&self) -> bool {
        self.trigger == TaskTrigger::Auto && self.requires.is_empty()
    }

    /// Whether this function applies to a target such as `os.linux` or `app.chrome`.
    pub fn applies_to(&self, kind: &str) -> bool {
        TargetPattern::parse(&self.target).is_ok_and(|pattern| pattern.matches(kind))
    }

    /// Validate the task's target and options.
    pub fn check_params(&self, params: &TaskParams) -> SchedResult<()> {
        let invalid = |message: String| Err(SchedError::InvalidParams(message));
        match self.scope {
            AnalyzerScope::Target if params.system_id.is_none() => {
                return invalid(format!("{} 需要选择一个目标", self.display_name));
            }
            AnalyzerScope::Files if params.node_id.is_none() => {
                return invalid(format!("{} 需要选择一个文件", self.display_name));
            }
            AnalyzerScope::Target | AnalyzerScope::Files | AnalyzerScope::Evidence => {}
        }
        for (id, value) in &params.options {
            let Some(option) = self.options.iter().find(|option| option.id == *id) else {
                return invalid(format!("{} 没有选项 {id}", self.display_name));
            };
            option.check(value)?;
        }
        Ok(())
    }
}

impl FunctionOption {
    fn check(&self, value: &serde_json::Value) -> SchedResult<()> {
        let known = |choice: &str| self.choices.iter().any(|item| item.id == choice);
        let valid = match (self.kind, value) {
            (OptionKind::Flag, serde_json::Value::Bool(_)) => true,
            (OptionKind::Text, serde_json::Value::String(text)) => text.len() <= 4096,
            (OptionKind::Choice, serde_json::Value::String(choice)) => known(choice),
            (OptionKind::Multi, serde_json::Value::Array(items)) => {
                items.iter().all(|item| item.as_str().is_some_and(known))
            }
            _ => false,
        };
        if valid {
            Ok(())
        } else {
            Err(SchedError::InvalidParams(format!(
                "选项 {} 的值无效",
                self.id
            )))
        }
    }
}

pub fn function_name(plugin_id: &str, analyzer: &str) -> String {
    format!("{plugin_id}/{analyzer}")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FunctionRegistry {
    functions: Vec<SchedFunction>,
}

impl FunctionRegistry {
    pub fn from_definitions(definitions: &[PluginDefinition]) -> Self {
        let mut functions = Vec::new();
        let mut schemas = HashMap::new();
        for definition in definitions {
            let manifest = &definition.manifest;
            for analyzer in &manifest.analyzers {
                let emitted = manifest.emitted_schemas(analyzer);
                let mut traits: Vec<String> = emitted
                    .iter()
                    .flat_map(|schema| lovelycarve_plugin::schema::traits::implemented(schema))
                    .map(str::to_owned)
                    .collect();
                traits.sort_unstable();
                traits.dedup();
                schemas.insert(function_name(&manifest.id, &analyzer.id), emitted);
                functions.push(SchedFunction {
                    reads: analyzer
                        .reads
                        .iter()
                        .map(|read| FunctionRead {
                            source: read.source.clone(),
                            optional: read.optional,
                            scope: read.scope,
                            fields: read.fields.clone(),
                            provided_by: read.provided_by.clone(),
                            producers: Vec::new(),
                        })
                        .collect(),
                    traits,
                    unavailable: None,
                    function: function_name(&manifest.id, &analyzer.id),
                    plugin_id: manifest.id.clone(),
                    plugin_name: manifest.name.clone(),
                    plugin_version: manifest.version.clone(),
                    analyzer: analyzer.id.clone(),
                    display_name: analyzer.name.clone(),
                    type_name: analyzer.category.clone(),
                    target: analyzer.target.clone(),
                    scope: analyzer.scope,
                    trigger: analyzer.trigger,
                    internal: analyzer.internal,
                    single_instance: analyzer.single_instance,
                    emits: analyzer.result_types().map(str::to_owned).collect(),
                    provides: analyzer.provides.clone(),
                    requires: analyzer.requires.clone(),
                    extensions: analyzer.extensions.clone(),
                    mime_types: analyzer.mime_types.clone(),
                    inputs: analyzer.inputs.clone(),
                    options: analyzer
                        .options
                        .iter()
                        .map(|option| FunctionOption {
                            id: option.id.clone(),
                            kind: option.kind,
                            label: option.label.clone(),
                            choices: option
                                .choices
                                .iter()
                                .map(|choice| FunctionChoice {
                                    id: choice.id.clone(),
                                    label: choice.label.clone(),
                                })
                                .collect(),
                            default: option.default_json(),
                        })
                        .collect(),
                });
            }
        }
        functions.sort_by(|left, right| left.function.cmp(&right.function));
        super::read_graph::resolve(&mut functions, &schemas);
        Self { functions }
    }

    /// Automatic functions that read a type in `emitted`. Create their follow-up tasks after the
    /// producer succeeds.
    pub fn readers_of<'a>(
        &'a self,
        producer: &'a str,
    ) -> impl Iterator<Item = &'a SchedFunction> + 'a {
        self.functions.iter().filter(move |entry| {
            entry.trigger == TaskTrigger::Auto
                && entry.unavailable.is_none()
                && entry
                    .reads
                    .iter()
                    .any(|read| read.producers.iter().any(|name| name == producer))
        })
    }

    pub fn all(&self) -> &[SchedFunction] {
        &self.functions
    }

    pub fn get(&self, function: &str) -> Option<&SchedFunction> {
        self.functions
            .iter()
            .find(|entry| entry.function == function)
    }

    /// Functions that start automatically when evidence opens.
    pub fn auto_roots(&self) -> impl Iterator<Item = &SchedFunction> {
        self.functions.iter().filter(|entry| entry.is_auto_root())
    }

    /// Automatic functions waiting for one or more facts in `facts`.
    pub fn waiting_for<'a>(
        &'a self,
        facts: &'a [String],
    ) -> impl Iterator<Item = &'a SchedFunction> + 'a {
        self.functions.iter().filter(move |entry| {
            entry.trigger == TaskTrigger::Auto
                && entry
                    .requires
                    .iter()
                    .any(|required| facts.contains(required))
        })
    }

    /// Functions that provide `fact`.
    pub fn providers_of<'a>(
        &'a self,
        fact: &'a str,
    ) -> impl Iterator<Item = &'a SchedFunction> + 'a {
        self.functions
            .iter()
            .filter(move |entry| entry.provides.iter().any(|provided| provided == fact))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use serde_json::json;

    use super::*;
    use crate::core::extensions::plugin::test_manifest;

    /// A package from the members of its descriptor that matter
    /// ([`crate::core::extensions::plugin::test_descriptor`]).
    pub(in crate::core::extensions::task_scheduler) fn definition(
        body: serde_json::Value,
    ) -> PluginDefinition {
        PluginDefinition::from_manifest(std::path::PathBuf::from("."), test_manifest(body))
    }

    /// `first` runs when evidence comes online and provides a fact that
    /// `second` waits for; `manual` only runs on request.
    pub(in crate::core::extensions::task_scheduler) fn chain_definitions() -> Vec<PluginDefinition>
    {
        vec![
            definition(json!({
                "id": "org.test.first",
                "name": "First",
                "version": "1.0.0",
                "analyzers": [{
                    "id": "stage_one",
                    "label": "First · stage_one",
                    "target": "evidence",
                    "trigger": "auto",
                    "category": "filesystem",
                    "provides": ["stage_one_done"],
                }],
            })),
            definition(json!({
                "id": "org.test.second",
                "name": "Second",
                "version": "2.0.0",
                "analyzers": [{
                    "id": "stage_two",
                    "label": "Second · stage_two",
                    "target": "evidence",
                    "trigger": "auto",
                    "internal": true,
                    "requires": ["stage_one_done"],
                }],
            })),
            definition(json!({
                "id": "org.test.manual",
                "name": "Manual",
                "version": "3.0.0",
                "analyzers": [{
                    "id": "manual_scan",
                    "label": "Manual · manual_scan",
                    "target": "file",
                    "extensions": ["db"],
                }],
            })),
        ]
    }

    #[test]
    fn registry_lists_analyzers_sorted_by_function() {
        let registry = FunctionRegistry::from_definitions(&chain_definitions());
        assert_eq!(
            registry
                .all()
                .iter()
                .map(|function| function.function.as_str())
                .collect::<Vec<_>>(),
            vec![
                "org.test.first/stage_one",
                "org.test.manual/manual_scan",
                "org.test.second/stage_two",
            ]
        );
        let first = registry.get("org.test.first/stage_one").expect("first");
        assert_eq!(
            first,
            &SchedFunction {
                function: "org.test.first/stage_one".to_owned(),
                plugin_id: "org.test.first".to_owned(),
                plugin_name: "First".to_owned(),
                plugin_version: "1.0.0".to_owned(),
                analyzer: "stage_one".to_owned(),
                display_name: "First · stage_one".to_owned(),
                type_name: "filesystem".to_owned(),
                target: "evidence".to_owned(),
                scope: AnalyzerScope::Evidence,
                trigger: TaskTrigger::Auto,
                internal: false,
                single_instance: true,
                emits: vec!["test.stage_one".to_owned()],
                provides: vec!["stage_one_done".to_owned()],
                requires: Vec::new(),
                extensions: Vec::new(),
                mime_types: Vec::new(),
                inputs: Vec::new(),
                options: Vec::new(),
                reads: Vec::new(),
                traits: Vec::new(),
                unavailable: None,
            }
        );
        assert_eq!(
            registry
                .get("org.test.manual/manual_scan")
                .map(|function| function.type_name.as_str()),
            Some("analysis")
        );
    }

    #[test]
    fn facts_link_providers_to_the_analyzers_waiting_for_them() {
        let registry = FunctionRegistry::from_definitions(&chain_definitions());
        assert_eq!(
            registry
                .auto_roots()
                .map(|function| function.function.as_str())
                .collect::<Vec<_>>(),
            vec!["org.test.first/stage_one"]
        );
        let facts = vec!["stage_one_done".to_owned()];
        assert_eq!(
            registry
                .waiting_for(&facts)
                .map(|function| function.function.as_str())
                .collect::<Vec<_>>(),
            vec!["org.test.second/stage_two"]
        );
        assert_eq!(
            registry
                .providers_of("stage_one_done")
                .map(|function| function.function.as_str())
                .collect::<Vec<_>>(),
            vec!["org.test.first/stage_one"]
        );
    }

    #[test]
    fn target_analyzers_match_kinds_and_carry_option_defaults() {
        let registry = FunctionRegistry::from_definitions(&[definition(json!({
            "id": "org.lovelycarve.linuxinfo",
            "name": "Linux信息",
            "version": "3.0.0",
            "analyzers": [{
                "id": "users",
                "label": "用户",
                "target": "os.linux",
                "category": "baseinfo",
                "emits": ["linux.user"],
                "options": [{
                    "id": "sources",
                    "type": "multi",
                    "label": "来源",
                    "choices": [{ "id": "passwd", "label": "passwd" }],
                }],
            }],
        }))]);
        let function = registry
            .get("org.lovelycarve.linuxinfo/users")
            .expect("function");
        assert_eq!(function.scope, AnalyzerScope::Target);
        assert!(function.applies_to("os.linux"));
        assert!(!function.applies_to("os.windows"));
        assert!(!function.applies_to("app.chrome"));
        assert_eq!(
            (function.target.as_str(), function.emits.clone()),
            ("os.linux", vec!["linux.user".to_owned()])
        );
        assert_eq!(function.options[0].default, json!([]));
        assert_eq!(function.trigger, TaskTrigger::Manually);
    }
}
