//! 任务批次:一次为一个插件在一个目标上的全部或部分分析器各建一条任务,
//! 参数里带同一个批次号([`TaskParams::batch`])。批次只用于分组(任务中心
//! 折叠显示、`analyze run --wait` 等待);调度、发布与重跑仍按单条任务,
//! 一个分析器失败只影响它自己。

use std::path::Path;

use serde::Serialize;

use super::{
    config::{SchedError, SchedResult},
    control::manual_target,
    dependence::LocatedTarget,
    functions::{function_name, SchedFunction},
    model::{SchedTaskRecord, TaskParams},
    scheduler::TaskScheduler,
    store::InsertOutcome,
};
use crate::core::extensions::plugin::AnalyzerScope;

/// A created batch.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchedBatch {
    /// The id every task created for the batch carries.
    pub batch_id: String,
    /// One task per analyzer, in analyzer order. An unfinished task of the
    /// same job stands in for a new one (and keeps its own batch).
    pub tasks: Vec<SchedTaskRecord>,
    /// How many of `tasks` were created.
    pub created: usize,
}

/// The scope of the target `params` names: a system or found target, a
/// file, or the whole evidence.
fn target_scope(params: &TaskParams) -> AnalyzerScope {
    if params.system_id.is_some() {
        AnalyzerScope::Target
    } else if params.node_id.is_some() {
        AnalyzerScope::Files
    } else {
        AnalyzerScope::Evidence
    }
}

/// Whether a file analyzer takes a file of this name: no declared
/// extensions and MIME types, or the name's extension among them.
fn accepts_name(function: &SchedFunction, name: Option<&str>) -> bool {
    if function.extensions.is_empty() && function.mime_types.is_empty() {
        return true;
    }
    let extension = name
        .and_then(|name| Path::new(name).extension())
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    extension.is_some_and(|extension| function.extensions.contains(&extension))
}

impl TaskScheduler {
    /// 建一批任务:`analyzers` 为空时取插件里适用于该目标、非内部的全部
    /// 分析器,否则取列出的分析器(各自按 [`Self::create_task`] 的规则校验)。
    /// 目标由 `params` 给出:`system_id` 是识别出的系统或探测器找到的目标,
    /// `node_id` 是文件,都没有是整个检材。每个选项只交给声明了它的分析器;
    /// 没有分析器声明的选项报错。全部校验通过才开始建任务。阻塞,在阻塞
    /// 线程上调用。
    pub fn create_batch(
        &self,
        plugin_id: &str,
        analyzers: &[String],
        image_id: &str,
        params: TaskParams,
    ) -> SchedResult<SchedBatch> {
        let bound = self.require_bound()?;
        let (chosen, located) = self.choose(plugin_id, analyzers, image_id, &params)?;
        if let Some(option) = params.options.keys().find(|option| {
            !chosen.iter().any(|function| {
                function
                    .options
                    .iter()
                    .any(|declared| declared.id == **option)
            })
        }) {
            return Err(SchedError::InvalidParams(format!(
                "这批分析器都没有选项 {option}"
            )));
        }
        let evidence_id = bound
            .store
            .evidence_id_for_image(image_id)?
            .ok_or_else(|| SchedError::EvidenceUnknown(image_id.to_owned()))?;
        let batch_id = format!("batch-{}", uuid::Uuid::new_v4().simple());
        let mut targets = Vec::with_capacity(chosen.len());
        for function in &chosen {
            let mut own = params.clone();
            own.options.retain(|option, _| {
                function
                    .options
                    .iter()
                    .any(|declared| declared.id == *option)
            });
            own.batch = Some(batch_id.clone());
            targets.push(manual_target(function, evidence_id, own, &located)?);
        }
        let mut tasks: Vec<Option<SchedTaskRecord>> = vec![None; targets.len()];
        let mut created = 0;
        for index in producers_first(&chosen) {
            let outcome =
                self.insert_manual(&bound, &chosen[index], &targets[index], image_id, &located)?;
            if matches!(outcome, InsertOutcome::Created(_)) {
                created += 1;
            }
            tasks[index] = Some(outcome.into_record());
        }
        Ok(SchedBatch {
            batch_id,
            tasks: tasks.into_iter().flatten().collect(),
            created,
        })
    }

    /// The analyzers a batch of `plugin_id` on the target `params` names
    /// covers ([`Self::create_batch`]): the ones `analyzers` names, or every
    /// analyzer of the plugin that is not internal and applies to the
    /// target. Fails as `create_batch` does for an unknown plugin, analyzer
    /// or target and when none applies. Blocking (finds the evidence's
    /// targets for a target), on a blocking thread.
    pub fn batch_functions(
        &self,
        plugin_id: &str,
        analyzers: &[String],
        image_id: &str,
        params: &TaskParams,
    ) -> SchedResult<Vec<SchedFunction>> {
        self.choose(plugin_id, analyzers, image_id, params)
            .map(|(chosen, _)| chosen)
    }

    /// [`Self::batch_functions`], with the evidence's targets when the
    /// target is one of them.
    fn choose(
        &self,
        plugin_id: &str,
        analyzers: &[String],
        image_id: &str,
        params: &TaskParams,
    ) -> SchedResult<(Vec<SchedFunction>, Vec<LocatedTarget>)> {
        let registry = self.registry();
        if !registry
            .all()
            .iter()
            .any(|function| function.plugin_id == plugin_id)
        {
            return Err(SchedError::FunctionUnknown(plugin_id.to_owned()));
        }
        let scope = target_scope(params);
        let located = if scope == AnalyzerScope::Target {
            self.targets_for(image_id)
        } else {
            Vec::new()
        };
        let chosen: Vec<SchedFunction> = if analyzers.is_empty() {
            let kind = match &params.system_id {
                Some(target_id) => Some(
                    located
                        .iter()
                        .find(|target| target.id == *target_id)
                        .map(|target| target.kind.clone())
                        .ok_or_else(|| {
                            SchedError::InvalidParams(format!("检材上没有目标 {target_id}"))
                        })?,
                ),
                None => None,
            };
            registry
                .all()
                .iter()
                .filter(|function| {
                    function.plugin_id == plugin_id
                        && !function.internal
                        && function.scope == scope
                        && kind.as_deref().is_none_or(|kind| function.applies_to(kind))
                        && (scope != AnalyzerScope::Files
                            || accepts_name(function, params.file_name.as_deref()))
                })
                .cloned()
                .collect()
        } else {
            analyzers
                .iter()
                .map(|analyzer| {
                    let name = function_name(plugin_id, analyzer);
                    registry
                        .get(&name)
                        .cloned()
                        .ok_or(SchedError::FunctionUnknown(name))
                })
                .collect::<SchedResult<_>>()?
        };
        if chosen.is_empty() {
            return Err(SchedError::InvalidParams(format!(
                "插件 {plugin_id} 没有适用于该目标的分析器"
            )));
        }
        Ok((chosen, located))
    }
}

/// The order to insert a batch in: each analyzer after the analyzers of the
/// batch it reads from, so it waits for the batch's own tasks of them.
fn producers_first(chosen: &[SchedFunction]) -> Vec<usize> {
    let mut done = vec![false; chosen.len()];
    let mut order = Vec::with_capacity(chosen.len());
    loop {
        let mut progressed = false;
        for (index, function) in chosen.iter().enumerate() {
            if done[index] {
                continue;
            }
            let blocked = chosen.iter().enumerate().any(|(other, candidate)| {
                other != index
                    && !done[other]
                    && function
                        .reads
                        .iter()
                        .any(|read| read.producers.contains(&candidate.function))
            });
            if !blocked {
                done[index] = true;
                order.push(index);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    // Analyzers on a read cycle are unavailable; keep them for the error.
    order.extend((0..chosen.len()).filter(|index| !done[*index]));
    order
}
