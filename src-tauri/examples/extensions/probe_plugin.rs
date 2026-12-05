//! Run analyzers of a built plugin package on an image, through the same
//! pipeline as a task (worker process, view, declared inputs, records.db),
//! and save the published records and the run audits as JSON.
//!
//! usage: probe_plugin <image> <plugin-id> <analyzer>[,<analyzer>…] | '*'
//!        <output-json> [--target <target id> | --file <root id> <path>]
//!
//! The targets of the image — identified systems and what the installed
//! detectors find — are printed first. `*` runs every target and evidence
//! analyzer of the package that applies to the evidence, one worker per
//! analyzer, into one temporary case; without `--target` a target analyzer
//! runs on the first target it applies to.
use anyhow::Context;
use lovelycarve_lib::core::{
    analysis::identify::targets::{EvidenceTargets, TargetCache, TargetEntry},
    analysis::results::{record_query, record_store},
    extensions::plugin::{
        evidence_targets, prepare_run, AnalyzerManifest, AnalyzerScope, PluginDefinition,
        PluginManager, RunPlan, RunTargetSpec,
    },
    filesystem::evidence_session::EvidenceSession,
    filesystem::fs_source_location::source_chain,
};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

const USAGE: &str = "usage: probe_plugin <image> <plugin-id> <analyzer>[,<analyzer>…] | '*' \
                     <output-json> [--target <target id> | --file <root id> <path>]";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    anyhow::ensure!(arguments.len() >= 4, "{USAGE}");
    let image = Arc::new(EvidenceSession::open(&arguments[0])?);
    let plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins");
    let manager = PluginManager::discover(&[plugins], None)?;
    let definition = manager.definition(&arguments[1])?;
    let targets = evidence_targets(&TargetCache::default(), &image, &manager.definitions());
    let entries = targets.entries();
    for target in &entries {
        println!("target {} [{}] ({})", target.id, target.kind, target.label);
    }
    let flag = arguments.get(4).map(String::as_str);
    let analyzers: Vec<AnalyzerManifest> = if arguments[2] == "*" {
        definition
            .manifest
            .analyzers
            .iter()
            .filter(|analyzer| match analyzer.scope {
                AnalyzerScope::Target => entries
                    .iter()
                    .any(|target| analyzer.applies_to(&target.kind)),
                AnalyzerScope::Evidence => true,
                AnalyzerScope::Files => false,
            })
            .cloned()
            .collect()
    } else {
        arguments[2]
            .split(',')
            .map(|id| {
                definition
                    .manifest
                    .analyzer(id)
                    .cloned()
                    .with_context(|| format!("the package does not declare analyzer {id}"))
            })
            .collect::<anyhow::Result<_>>()?
    };
    anyhow::ensure!(!analyzers.is_empty(), "no analyzer applies to the evidence");

    // A temporary case, so the user's open case is never touched.
    let case = tempfile::tempdir()?;
    let label = image
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut runs = Vec::new();
    // By record type: several analyzers can emit the same.
    let mut records: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for analyzer in &analyzers {
        let target = run_target(&image, analyzer, &entries, flag, &arguments)?;
        let run_id = run_analyzer(
            &manager,
            &definition,
            analyzer,
            &target,
            &image,
            &targets,
            &label,
            case.path(),
        )
        .await
        .with_context(|| format!("analyzer {}", analyzer.id))?;
        let connection = record_query::open(case.path(), &image.id)?.context("records.db")?;
        for record_type in record_query::run_record_types(&connection, &run_id)? {
            let name = record_type.schema.record_type;
            let items = all_records(&connection, &run_id, &name)?;
            records.entry(name).or_default().extend(items);
        }
        runs.push(record_query::run_audit(&connection, &run_id)?);
    }
    manager.shutdown().await;

    let counts: BTreeMap<_, _> = records
        .iter()
        .map(|(name, items)| (name.clone(), items.len()))
        .collect();
    std::fs::write(
        &arguments[3],
        serde_json::to_vec_pretty(&serde_json::json!({
            "imageId": image.id,
            "runs": runs,
            "records": records,
        }))?,
    )?;
    println!("counts={counts:?}");
    Ok(())
}

/// The target `analyzer` runs on.
fn run_target(
    image: &Arc<EvidenceSession>,
    analyzer: &AnalyzerManifest,
    targets: &[TargetEntry],
    flag: Option<&str>,
    arguments: &[String],
) -> anyhow::Result<RunTargetSpec> {
    Ok(match (analyzer.scope, flag) {
        (AnalyzerScope::Target, Some("--target")) => RunTargetSpec::Target {
            target_id: arguments.get(5).context("--target needs an id")?.clone(),
        },
        (AnalyzerScope::Target, _) => RunTargetSpec::Target {
            target_id: targets
                .iter()
                .find(|target| analyzer.applies_to(&target.kind))
                .context("no target of the evidence fits the analyzer")?
                .id
                .clone(),
        },
        (AnalyzerScope::Evidence, _) => RunTargetSpec::Evidence,
        (AnalyzerScope::Files, Some("--file")) => {
            let root = arguments.get(5).context("--file needs a root id")?;
            let path = arguments.get(6).context("--file needs a path")?;
            let chain = source_chain(image, root, path)?;
            let node = chain.last().context("input file was not located")?;
            RunTargetSpec::File {
                node_id: node.id.clone(),
                name: node.name.clone(),
            }
        }
        (AnalyzerScope::Files, _) => anyhow::bail!("a files analyzer needs --file <root> <path>"),
    })
}

/// Runs one analyzer in its own worker and publishes the run.
#[allow(clippy::too_many_arguments)]
async fn run_analyzer(
    manager: &PluginManager,
    definition: &PluginDefinition,
    analyzer: &AnalyzerManifest,
    target: &RunTargetSpec,
    image: &Arc<EvidenceSession>,
    targets: &EvidenceTargets,
    label: &str,
    case_dir: &std::path::Path,
) -> anyhow::Result<String> {
    let worker = manager.start_worker(&definition.manifest.id).await?;
    let run_id = format!("run_{}", uuid::Uuid::new_v4().simple());
    let prepared = prepare_run(
        &RunPlan {
            case_dir,
            image,
            definition,
            analyzer,
            target,
            options: &serde_json::Map::new(),
            targets,
            library_sha256: worker.library_sha256(),
            evidence_label: label,
        },
        &run_id,
        Arc::new(|current, total| tracing::info!("progress {current}/{total:?}")),
        &tokio_util::sync::CancellationToken::new(),
    )?;
    let started = std::time::Instant::now();
    let finish = worker
        .run(Arc::clone(&prepared.context), &prepared.start)
        .await;
    if let Err(error) = worker.shutdown().await {
        tracing::debug!("worker shutdown: {error}");
    }
    let finish = finish.context("the run failed")?;
    let elapsed = started.elapsed();
    record_store::publish(
        case_dir,
        &image.id,
        &run_id,
        &record_store::RunCompletion {
            summary: finish.summary.as_deref(),
            finished_at: &chrono::Utc::now().to_rfc3339(),
            read_faults: &prepared.context.read_faults(),
            inputs: Some(&prepared.context.opened_inputs()),
            upstream: &prepared.context.upstream_audit(),
        },
    )?
    .context("the run was not published")?;
    println!(
        "{} {} elapsed={elapsed:?}",
        analyzer.id,
        finish.summary.as_deref().unwrap_or_default()
    );
    Ok(run_id)
}

/// Every record of one type of a run, page by page.
fn all_records(
    connection: &rusqlite::Connection,
    run_id: &str,
    record_type: &str,
) -> anyhow::Result<Vec<record_query::StoredRecord>> {
    let mut items = Vec::new();
    let mut skip = 0;
    loop {
        let page = record_query::records_page(
            connection,
            &record_query::RecordsQuery {
                run_id,
                record_type,
                bcp_scope: None,
                group: None,
                keyword: None,
                filters: &[],
                sort: None,
                descending: false,
                skip,
                limit: record_query::MAX_PAGE_LIMIT,
            },
        )?;
        let fetched = page.items.len() as i64;
        items.extend(page.items);
        skip += fetched;
        if fetched == 0 || skip as u64 >= page.total {
            break;
        }
    }
    Ok(items)
}
