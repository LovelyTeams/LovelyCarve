//! `analyze try`: one analyzer of a package directory, installed or not (a
//! built package, or a declarative `package.toml` built in memory), run on
//! loaded evidence the way a task runs it — same worker, views, inputs and
//! staging — but in a scratch case directory that goes away afterwards. The
//! case keeps nothing: no task, no published run, no timeline points. Reads
//! of other analyzers' records see nothing, since the scratch case has no
//! published runs.

use std::{path::Path, sync::Arc};

use anyhow::Context as _;

use crate::{
    core::{
        analysis::{
            identify::targets::EvidenceTargets,
            results::{
                record_query::{self, RunAudit, MAX_PAGE_LIMIT},
                record_store,
                result_read::{self, ReadScope, RowsPage, RowsQuery},
            },
        },
        common::{error::Failure, ids::ImageId},
        extensions::plugin::{
            find_targets, package_detectors, prepare_run, AnalyzerScope, PluginDefinition,
            ProgressSink, RunPlan, RunTargetSpec,
        },
    },
    state::AppState,
};

/// Most records a try run reads back per record type.
pub const MAX_TRY_RECORDS: usize = 10_000;

/// What a try run produced.
pub struct TryOutcome {
    pub plugin_id: String,
    pub analyzer: String,
    /// The target's id; empty for the whole evidence.
    pub target: String,
    pub summary: Option<String>,
    pub audit: Option<RunAudit>,
    /// The records of every record type the analyzer emits, in emission
    /// order.
    pub pages: Vec<RowsPage>,
    /// Some record type had more than [`MAX_TRY_RECORDS`] records.
    pub truncated: bool,
}

/// The package in `directory`: a built package as it is, or a declarative
/// `package.toml` built into a `plugin.json` under `scratch` (the executor
/// reads the package from its directory). Blocking.
fn load_package(directory: &Path, scratch: &Path) -> anyhow::Result<PluginDefinition> {
    if directory
        .join(lovelycarve_plugin::descriptor::FILE_NAME)
        .is_file()
    {
        return PluginDefinition::load(directory, true)
            .map_err(|error| anyhow::anyhow!(Failure::invalid_input(error.to_string())));
    }
    let descriptor = lovelycarve_plugin::declarative::load(directory)
        .map_err(|message| anyhow::anyhow!(Failure::invalid_input(message)))?;
    let package = scratch.join("package");
    std::fs::create_dir_all(&package)?;
    std::fs::write(
        package.join(lovelycarve_plugin::descriptor::FILE_NAME),
        serde_json::to_vec_pretty(&descriptor)?,
    )?;
    PluginDefinition::load(&package, true)
        .map_err(|error| anyhow::anyhow!(Failure::invalid_input(error.to_string())))
}

/// Runs `analyzer` of the package in `package` on `image_id`'s `target`
/// (the first target it applies to when absent; nothing for an evidence
/// analyzer) and reads its records back.
pub async fn try_analyzer(
    state: &AppState,
    image_id: &ImageId,
    package: &Path,
    analyzer: &str,
    target: Option<&str>,
) -> anyhow::Result<TryOutcome> {
    let manager = state
        .plugins
        .read()
        .clone()
        .context(Failure::not_found("插件运行时尚未初始化"))?;
    let image = state
        .images
        .lock()
        .await
        .get(image_id)
        .cloned()
        .with_context(|| Failure::not_found(format!("检材 {image_id} 未加载")))?;
    let scratch = tempfile::tempdir()?;
    let definition = {
        let (package, scratch) = (package.to_owned(), scratch.path().to_owned());
        tokio::task::spawn_blocking(move || load_package(&package, &scratch)).await??
    };
    let analyzer = definition
        .manifest
        .analyzer(analyzer)
        .cloned()
        .with_context(|| {
            Failure::not_found(format!("{} 没有分析器 {analyzer}", definition.manifest.id))
        })?;
    // The package's own detectors find targets as if it were installed.
    let targets = {
        let (cache, image) = (Arc::clone(&state.targets), Arc::clone(&image));
        let mut definitions: Vec<PluginDefinition> = manager
            .definitions()
            .iter()
            .filter(|installed| installed.manifest.id != definition.manifest.id)
            .cloned()
            .collect();
        definitions.push(definition.clone());
        tokio::task::spawn_blocking(move || {
            let systems = cache.systems(&image);
            let found = find_targets(&image, &systems, &package_detectors(&definitions));
            EvidenceTargets {
                systems,
                found: Arc::new(found),
            }
        })
        .await?
    };
    let spec = match analyzer.scope {
        AnalyzerScope::Evidence => RunTargetSpec::Evidence,
        AnalyzerScope::Files => anyhow::bail!(Failure::invalid_input(format!(
            "{} 是文件分析器；analyze try 运行系统、目标与检材分析器",
            analyzer.id
        ))),
        AnalyzerScope::Target => {
            let entries = targets.entries();
            let chosen = match target {
                Some(id) => entries
                    .iter()
                    .find(|entry| entry.id == id)
                    .with_context(|| {
                        Failure::not_found(format!("检材上没有目标 {id}（analyze ls 列出目标）"))
                    })?,
                None => entries
                    .iter()
                    .find(|entry| analyzer.applies_to(&entry.kind))
                    .with_context(|| {
                        Failure::not_found(format!(
                            "检材上没有 {} 适用的 {} 目标",
                            analyzer.id, analyzer.target
                        ))
                    })?,
            };
            anyhow::ensure!(
                analyzer.applies_to(&chosen.kind),
                Failure::invalid_input(format!(
                    "{} 运行在 {} 上，目标 {} 是 {}",
                    analyzer.id, analyzer.target, chosen.id, chosen.kind
                ))
            );
            RunTargetSpec::Target {
                target_id: chosen.id.clone(),
            }
        }
    };
    let worker = manager.start_worker_for(definition.clone()).await?;
    let run_id = format!("run_{}", uuid::Uuid::new_v4().simple());
    let case_dir = scratch.path().join("case");
    std::fs::create_dir_all(&case_dir)?;
    let prepared = {
        let (case_dir, image, definition, analyzer, spec, run_id) = (
            case_dir.clone(),
            Arc::clone(&image),
            definition.clone(),
            analyzer.clone(),
            spec.clone(),
            run_id.clone(),
        );
        let library_sha256 = worker.library_sha256().map(str::to_owned);
        tokio::task::spawn_blocking(move || {
            let evidence_label = image
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| image.id.to_string());
            let progress: ProgressSink = Arc::new(|_, _| {});
            prepare_run(
                &RunPlan {
                    case_dir: &case_dir,
                    image: &image,
                    definition: &definition,
                    analyzer: &analyzer,
                    target: &spec,
                    options: &serde_json::Map::new(),
                    targets: &targets,
                    library_sha256: library_sha256.as_deref(),
                    evidence_label: &evidence_label,
                },
                &run_id,
                progress,
                &tokio_util::sync::CancellationToken::new(),
            )
        })
        .await??
    };
    let finish = worker
        .run(Arc::clone(&prepared.context), &prepared.start)
        .await;
    if let Err(error) = worker.shutdown().await {
        tracing::debug!(plugin_id = %worker.plugin_id(), "try worker shutdown failed: {error}");
    }
    let finish = finish.context("插件运行失败")?;
    let context = prepared.context;
    let completion = (
        chrono::Utc::now().to_rfc3339(),
        context.read_faults(),
        context.opened_inputs(),
        context.upstream_audit(),
    );
    let image_key = image.id.to_string();
    let emitted: Vec<String> = analyzer.result_types().map(str::to_owned).collect();
    let summary = finish.summary.clone();
    let (audit, pages, truncated) = tokio::task::spawn_blocking(move || {
        let (finished_at, read_faults, inputs, upstream) = completion;
        record_store::publish(
            &case_dir,
            &image_key,
            &run_id,
            &record_store::RunCompletion {
                summary: summary.as_deref(),
                finished_at: &finished_at,
                read_faults: &read_faults,
                inputs: Some(&inputs),
                upstream: &upstream,
            },
        )?;
        let connection =
            record_query::open(&case_dir, &image_key)?.context("试运行没有写下结果库")?;
        let audit = record_query::run_audit(&connection, &run_id)?;
        let mut pages = Vec::new();
        let mut truncated = false;
        for record_type in emitted {
            let scope = ReadScope {
                record_type,
                runs: vec![run_id.clone()],
                ..ReadScope::default()
            };
            let mut cursor: Option<String> = None;
            let mut page: Option<RowsPage> = None;
            loop {
                let next = match result_read::rows(
                    &connection,
                    &RowsQuery {
                        scope: &scope,
                        keyword: None,
                        filters: &[],
                        bcp_scope: None,
                        group: None,
                        sort: None,
                        descending: false,
                        limit: MAX_PAGE_LIMIT,
                        cursor: cursor.as_deref(),
                    },
                )? {
                    result_read::Resolved::Found(next) => next,
                    result_read::Resolved::NotProduced => break,
                };
                cursor = next.next_cursor.clone();
                match &mut page {
                    Some(page) => page.items.extend(next.items),
                    None => page = Some(next),
                }
                let read = page.as_ref().map_or(0, |page| page.items.len());
                if read >= MAX_TRY_RECORDS {
                    truncated |= cursor.is_some() || read > MAX_TRY_RECORDS;
                    break;
                }
                if cursor.is_none() {
                    break;
                }
            }
            if let Some(mut page) = page {
                page.items.truncate(MAX_TRY_RECORDS);
                page.next_cursor = None;
                pages.push(page);
            }
        }
        anyhow::Ok((audit, pages, truncated))
    })
    .await??;
    Ok(TryOutcome {
        plugin_id: definition.manifest.id.clone(),
        analyzer: analyzer.id.clone(),
        target: spec.key().to_owned(),
        summary: finish.summary,
        audit,
        pages,
        truncated,
    })
}
