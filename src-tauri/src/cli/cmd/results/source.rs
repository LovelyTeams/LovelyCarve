//! Where `results` reads: a case's directory, its evidence under their
//! aliases, and the installed packages — taken from the running process or
//! straight from the case files and package directories.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

use crate::{
    cli::{
        exec::Exec,
        render,
        workspace::{self, Evidence, ALIAS_KEY},
        CliError,
    },
    core::{
        analysis::results::{models::RecordSource, record_query},
        casework::{case_ledger, case_ledger_evidence, case_paths},
        common::ids::ImageId,
        extensions::{
            plugin::{is_package_directory, PluginDefinition},
            task_scheduler::{FunctionRegistry, TaskFilter, TaskStore},
        },
    },
};

/// Where `results` reads: the case directory and its evidence.
pub struct ResultSource {
    pub case_dir: PathBuf,
    /// `(alias, image id)` of each evidence item of the case.
    pub evidence: Vec<(String, ImageId)>,
    /// The installed packages; `None` reads their descriptors on demand.
    pub packages: Option<Vec<PluginDefinition>>,
}

impl ResultSource {
    /// The source of a case read straight from its files: `case.db` for the
    /// evidence and the aliases a process opening the case would give them.
    pub fn of_case(case_dir: &Path) -> Result<Self, CliError> {
        let ledger = case_ledger::open(&case_paths::ledger_path(case_dir))?;
        let registered: Vec<(ImageId, String)> = case_ledger_evidence::list(&ledger)?
            .into_iter()
            .map(|record| (ImageId::from(record.uid), record.path))
            .collect();
        let stored: HashMap<String, String> = case_ledger::settings_query(&ledger, ALIAS_KEY)?
            .into_iter()
            .collect();
        Ok(Self {
            case_dir: case_dir.to_owned(),
            evidence: workspace::case_aliases(&registered, &stored),
            packages: None,
        })
    }

    /// The source of the case a process holds: its evidence under the
    /// aliases the process gives them, and the packages it loaded.
    pub async fn of_exec(exec: &Exec) -> Result<Self, CliError> {
        let case_dir = exec.case_dir().await.ok_or_else(|| {
            CliError::new(
                "usage",
                "分析结果在案件里：用 -C <案件目录> 或 case open 打开案件",
            )
        })?;
        let evidence = exec.evidence().await?;
        Ok(Self::held(exec, case_dir, &evidence))
    }

    /// The source of the case in `case_dir` a process holds, with its
    /// evidence as the process lists it.
    pub fn held(exec: &Exec, case_dir: String, evidence: &[Evidence]) -> Self {
        Self {
            case_dir: PathBuf::from(case_dir),
            evidence: evidence
                .iter()
                .filter(|item| item.in_case)
                .map(|item| (item.alias.clone(), item.image_id.clone()))
                .collect(),
            packages: exec
                .state
                .plugins
                .read()
                .clone()
                .map(|manager| manager.definitions().as_ref().clone()),
        }
    }

    /// The evidence an alias names, or the only evidence item.
    pub fn resolve(&self, alias: Option<&str>) -> Result<(String, ImageId), CliError> {
        let list = || {
            self.evidence
                .iter()
                .map(|(alias, _)| alias.as_str())
                .collect::<Vec<_>>()
                .join("、")
        };
        if let Some(alias) = alias.map(|alias| alias.trim_start_matches('/')) {
            return self
                .evidence
                .iter()
                .find(|(known, _)| known.eq_ignore_ascii_case(alias))
                .cloned()
                .ok_or_else(|| {
                    CliError::new(
                        "notFound",
                        format!("案件里没有名为 {alias} 的检材；可用：{}", list()),
                    )
                });
        }
        match self.evidence.as_slice() {
            [only] => Ok(only.clone()),
            [] => Err(CliError::new("noImage", "案件里还没有检材")),
            _ => Err(CliError::new(
                "usage",
                format!("有多个检材，请用 --evidence 指定别名：{}", list()),
            )),
        }
    }

    /// The evidence's `records.db`; `None` before its first run.
    pub fn records(&self, image_id: &str) -> Result<Option<rusqlite::Connection>, CliError> {
        Ok(record_query::open(&self.case_dir, image_id)?)
    }

    pub fn packages(&self) -> Vec<PluginDefinition> {
        self.packages.clone().unwrap_or_else(discover_packages)
    }

    /// `notFound` for a record type no published run declared, naming the
    /// analyzers that emit it and how their latest tasks on the evidence
    /// stand.
    pub fn not_produced(&self, image_id: &str, record_type: &str) -> CliError {
        let registry = FunctionRegistry::from_definitions(&self.packages());
        let tasks = TaskStore::open(&case_paths::ledger_path(&self.case_dir))
            .ok()
            .and_then(|store| {
                let evidence_id = store.evidence_id_for_image(image_id).ok().flatten()?;
                store
                    .list(&TaskFilter {
                        evidence_id: Some(evidence_id),
                        include_internal: true,
                    })
                    .ok()
            })
            .unwrap_or_default();
        // A trait (`@account`) is produced by the analyzers whose record
        // types implement it.
        let produces =
            |function: &crate::core::extensions::task_scheduler::SchedFunction| match record_type
                .strip_prefix('@')
            {
                Some(name) => function
                    .traits
                    .iter()
                    .any(|implemented| implemented == name),
                None => function.emits.iter().any(|emitted| emitted == record_type),
            };
        let producers: Vec<Value> = registry
            .all()
            .iter()
            .filter(|function| produces(function))
            .map(|function| {
                let latest = tasks
                    .iter()
                    .filter(|task| task.name == function.function)
                    .max_by_key(|task| task.id);
                json!({
                    "analyzer": function.function,
                    "name": function.display_name,
                    "target": function.target,
                    "task": latest.map(|task| json!({
                        "id": format!("plugin:{}", task.id),
                        "status": task.status,
                        "target": task.params.target_label,
                        "error": task.info.error,
                    })),
                })
            })
            .collect();
        let message = if producers.is_empty() {
            format!("没有已发布的运行产出 {record_type}，已安装的插件里也没有分析器产出它")
        } else {
            let names: Vec<String> = producers
                .iter()
                .map(|producer| render::cell(&producer["analyzer"]))
                .collect();
            format!(
                "没有已发布的运行产出 {record_type}；产出它的分析器：{}（用 analyze run 运行）",
                names.join("、")
            )
        };
        let mut error = CliError::new("notFound", message);
        error.details = Some(json!({ "recordType": record_type, "producers": producers }));
        error
    }
}

/// The package descriptors in the plugin directories, read without
/// starting or changing anything; packages that do not load are left out.
fn discover_packages() -> Vec<PluginDefinition> {
    let (roots, install_root) =
        crate::app::setup::plugin_locations(crate::host::default_app_data_dir().as_deref());
    let mut definitions: Vec<PluginDefinition> = Vec::new();
    for (root, removable) in install_root
        .iter()
        .map(|root| (root.clone(), true))
        .chain(roots.into_iter().map(|root| (root, false)))
    {
        let directories: Vec<PathBuf> = if is_package_directory(&root) {
            vec![root]
        } else {
            match std::fs::read_dir(&root) {
                Ok(entries) => entries
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .filter(|path| is_package_directory(path))
                    .collect(),
                Err(_) => Vec::new(),
            }
        };
        for directory in directories {
            match PluginDefinition::load(&directory, removable) {
                Ok(definition)
                    if !definitions
                        .iter()
                        .any(|known| known.id() == definition.id()) =>
                {
                    definitions.push(definition);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::debug!("package {} skipped: {error}", directory.display())
                }
            }
        }
    }
    definitions
}

/// Adds the address the CLI takes (`/<alias>/<volume>/<path>`) to each
/// `file` value of a record's `values`; `file_fields` names those fields.
pub fn address_file_values(values: &mut Value, file_fields: &[String], alias: &str) {
    for field in file_fields {
        let Some(location) = values.get_mut(field).and_then(Value::as_object_mut) else {
            continue;
        };
        let address = match (
            location.get("root").and_then(Value::as_str),
            location.get("path").and_then(Value::as_str),
        ) {
            (Some(root), Some(path)) => format!("/{alias}/{root}/{}", path.trim_start_matches('/')),
            _ => continue,
        };
        location.insert("address".to_owned(), json!(address));
    }
}

/// The ids of the `file` columns among `columns`.
pub fn file_fields(
    columns: &[crate::core::analysis::results::models::RecordColumn],
) -> Vec<String> {
    columns
        .iter()
        .filter(|column| column.kind == "file")
        .map(|column| column.id.clone())
        .collect()
}

/// Adds to each source of a record the address the CLI takes:
/// `/<alias>/<volume>/<path>`, else `/<alias>/@<node id>`.
pub fn address_sources(sources: &mut Value, alias: &str) {
    let Some(items) = sources.as_array_mut() else {
        return;
    };
    for item in items {
        let Ok(source) = serde_json::from_value::<RecordSource>(item.clone()) else {
            continue;
        };
        let address = match (&source.root, &source.path, &source.node_id) {
            (Some(root), Some(path), _) => {
                Some(format!("/{alias}/{root}/{}", path.trim_start_matches('/')))
            }
            (_, _, Some(node_id)) => Some(format!("/{alias}/@{node_id}")),
            _ => None,
        };
        if let (Some(address), Some(fields)) = (address, item.as_object_mut()) {
            fields.insert("address".to_owned(), json!(address));
        }
    }
}
