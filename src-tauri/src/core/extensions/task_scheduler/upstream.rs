//! Start producers on demand when creating tasks that read another analyzer's records (`reads`) or
//! wait for profile facts (`requires`). For each producer within the read scope:
//!
//! - Reuse a published run.
//! - Wait for an existing unfinished task.
//! - Otherwise create a producer task, recursively handling its own producers, and wait for it.
//!
//! Record pending task IDs in `depends_on`, for example `12,15?`, where `?` marks an optional
//! producer. Dispatch waits for all of them to finish. A failed or cancelled required reader
//! dependency makes the task fail with an unsatisfied dependency. Optional reads and profile facts
//! can proceed after producer failure. The scope includes the target, its parent targets, and the
//! evidence item. Evidence-wide reads also include every target on that evidence.

use std::collections::{HashMap, HashSet};

use super::{
    config::{SchedError, SchedResult},
    dependence::{new_task_for_function, target_params, LocatedTarget, TaskTarget},
    functions::{FunctionRegistry, SchedFunction},
    model::{SchedTaskRecord, SchedTaskStatus, TaskParams},
    store::{InsertOutcome, TaskStore},
};
use crate::core::extensions::plugin::{AnalyzerScope, TaskTrigger};
use lovelycarve_plugin::descriptor::ReadScope;

/// One task a task waits for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Wait {
    pub task_id: i64,
    /// The producer of an optional read or a profile fact: its failure does
    /// not block the waiting task.
    pub optional: bool,
}

/// `depends_on` as the ledger keeps it.
pub fn format_waits(waits: &[Wait]) -> String {
    waits
        .iter()
        .map(|wait| {
            if wait.optional {
                format!("{}?", wait.task_id)
            } else {
                wait.task_id.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The waits of a `depends_on` value. Entries that are no task id (rows of
/// older cases) are ignored.
pub fn parse_waits(text: &str) -> Vec<Wait> {
    text.split(',')
        .filter_map(|entry| {
            let entry = entry.trim();
            let (id, optional) = match entry.strip_suffix('?') {
                Some(id) => (id, true),
                None => (entry, false),
            };
            id.parse().ok().map(|task_id| Wait { task_id, optional })
        })
        .collect()
}

/// Where a waiting task stands.
#[derive(Clone, Debug, PartialEq)]
pub enum WaitState {
    Ready,
    Pending,
    /// A required producer failed, was cancelled or is gone.
    Unmet(String),
}

/// The state of the tasks `task` waits for.
pub fn wait_state(store: &TaskStore, task: &SchedTaskRecord) -> anyhow::Result<WaitState> {
    let mut pending = false;
    for wait in parse_waits(&task.dependence) {
        let Some(producer) = store.get(wait.task_id)? else {
            if !wait.optional {
                return Ok(WaitState::Unmet(format!(
                    "依赖的任务 {} 已删除",
                    wait.task_id
                )));
            }
            continue;
        };
        match producer.status {
            SchedTaskStatus::Success => {}
            SchedTaskStatus::Failed | SchedTaskStatus::Cancel if wait.optional => {}
            SchedTaskStatus::Failed | SchedTaskStatus::Cancel => {
                let target = producer
                    .params
                    .target_label
                    .clone()
                    .unwrap_or_else(|| producer.params.target_key().to_owned());
                return Ok(WaitState::Unmet(if target.is_empty() {
                    format!("依赖未满足：{} 没有成功", producer.display_name)
                } else {
                    format!("依赖未满足：{}（{target}）没有成功", producer.display_name)
                }));
            }
            SchedTaskStatus::Created
            | SchedTaskStatus::Queued
            | SchedTaskStatus::Running
            | SchedTaskStatus::Pause
            | SchedTaskStatus::Offline => pending = true,
        }
    }
    Ok(if pending {
        WaitState::Pending
    } else {
        WaitState::Ready
    })
}

/// Plans the producers of new tasks on one evidence item (see the module
/// docs).
pub struct Planner<'a> {
    pub store: &'a TaskStore,
    pub registry: &'a FunctionRegistry,
    pub evidence_id: i64,
    /// The evidence's targets, parents included.
    pub targets: &'a [LocatedTarget],
    /// Job keys (`<function>#<target>`) with a published run.
    pub published: &'a HashSet<String>,
    /// Producer tasks this planning created, in creation order.
    pub created: Vec<SchedTaskRecord>,
    /// Jobs being planned (a profile-fact loop stops here).
    visiting: Vec<String>,
    /// Jobs already planned: the task waited for, none when published.
    planned: HashMap<String, Option<i64>>,
}

impl<'a> Planner<'a> {
    pub fn new(
        store: &'a TaskStore,
        registry: &'a FunctionRegistry,
        evidence_id: i64,
        targets: &'a [LocatedTarget],
        published: &'a HashSet<String>,
    ) -> Self {
        Self {
            store,
            registry,
            evidence_id,
            targets,
            published,
            created: Vec::new(),
            visiting: Vec::new(),
            planned: HashMap::new(),
        }
    }

    /// The tasks a new task of `function` on `target_key` waits for,
    /// creating producer tasks as needed.
    pub fn waits(&mut self, function: &SchedFunction, target_key: &str) -> SchedResult<Vec<Wait>> {
        if let Some(reason) = &function.unavailable {
            return Err(SchedError::InvalidParams(format!(
                "{} 不可用：{reason}",
                function.display_name
            )));
        }
        self.visiting.push(job_key(&function.function, target_key));
        let waits = self.plan(function, target_key);
        self.visiting.pop();
        waits
    }

    fn plan(&mut self, function: &SchedFunction, target_key: &str) -> SchedResult<Vec<Wait>> {
        let mut waits: Vec<Wait> = Vec::new();
        let add = |waits: &mut Vec<Wait>, wait: Wait| match waits
            .iter_mut()
            .find(|known| known.task_id == wait.task_id)
        {
            Some(known) => known.optional &= wait.optional,
            None => waits.push(wait),
        };
        for read in &function.reads {
            let scope = match read.scope {
                ReadScope::Target => self.chain(target_key),
                ReadScope::Evidence => self.everything(),
            };
            let mut found = false;
            for name in &read.producers {
                let Some(producer) = self.registry.get(name) else {
                    continue;
                };
                for (key, kind) in &scope {
                    if !fits(producer, kind.as_deref()) {
                        continue;
                    }
                    found = true;
                    if let Some(task_id) = self.ensure(producer, key, false)? {
                        add(
                            &mut waits,
                            Wait {
                                task_id,
                                optional: read.optional,
                            },
                        );
                    }
                }
            }
            if !found && !read.optional {
                return Err(SchedError::InvalidParams(format!(
                    "{} 读取 {}，但读取范围内没有能产出它的分析器",
                    function.display_name, read.source
                )));
            }
        }
        for fact in &function.requires {
            let scope = self.chain(target_key);
            let providers: Vec<&SchedFunction> = self.registry.providers_of(fact).collect();
            for provider in providers {
                for (key, kind) in &scope {
                    if fits(provider, kind.as_deref()) {
                        if let Some(task_id) = self.ensure(provider, key, true)? {
                            add(
                                &mut waits,
                                Wait {
                                    task_id,
                                    optional: true,
                                },
                            );
                        }
                    }
                }
            }
        }
        Ok(waits)
    }

    /// The task to wait for on `producer`'s job on `key`: none when it has
    /// a published run, its unfinished task, or a task created now.
    fn ensure(
        &mut self,
        producer: &SchedFunction,
        key: &str,
        fact: bool,
    ) -> SchedResult<Option<i64>> {
        let job = job_key(&producer.function, key);
        if let Some(planned) = self.planned.get(&job) {
            return Ok(*planned);
        }
        if self.published.contains(&job) || producer.unavailable.is_some() {
            self.planned.insert(job, None);
            return Ok(None);
        }
        if let Some(task) = self
            .store
            .unfinished_task(&producer.function, self.evidence_id, key)?
        {
            self.planned.insert(job, Some(task.id));
            return Ok(Some(task.id));
        }
        if self.visiting.contains(&job) {
            // Facts may loop (two analyzers each waiting for the other's
            // fact); reads may not (`read_graph` refuses cycles).
            if fact {
                return Ok(None);
            }
            return Err(SchedError::InvalidParams(format!(
                "{} 的读取关系成环",
                producer.display_name
            )));
        }
        self.visiting.push(job.clone());
        let own = self.plan(producer, key);
        self.visiting.pop();
        let own = own?;
        let mut new_task = new_task_for_function(
            producer,
            &TaskTarget {
                evidence_id: self.evidence_id,
                params: self.params_of(key),
            },
            TaskTrigger::Manually,
            None,
        );
        new_task.depends_on = format_waits(&own);
        let task = match self.store.insert_task(&new_task)? {
            InsertOutcome::Created(task) => {
                self.created.push(task.clone());
                task
            }
            InsertOutcome::Existing(task) => task,
        };
        self.planned.insert(job, Some(task.id));
        Ok(Some(task.id))
    }

    /// The target, the targets it was found on, and the evidence (`""`),
    /// with their kinds (none for the evidence).
    fn chain(&self, target_key: &str) -> Vec<(String, Option<String>)> {
        let mut chain = Vec::new();
        let mut current = Some(target_key.to_owned()).filter(|key| !key.is_empty());
        while let Some(key) = current {
            if chain.iter().any(|(known, _)| *known == key) {
                break;
            }
            let target = self.targets.iter().find(|target| target.id == key);
            chain.push((key, target.map(|target| target.kind.clone())));
            current = target.and_then(|target| target.parent.clone());
        }
        chain.push((String::new(), None));
        chain
    }

    /// Every target of the evidence and the evidence.
    fn everything(&self) -> Vec<(String, Option<String>)> {
        self.targets
            .iter()
            .map(|target| (target.id.clone(), Some(target.kind.clone())))
            .chain(std::iter::once((String::new(), None)))
            .collect()
    }

    fn params_of(&self, key: &str) -> TaskParams {
        match self.targets.iter().find(|target| target.id == key) {
            Some(target) => target_params(target),
            None => TaskParams::default(),
        }
    }
}

/// Whether `producer` runs on a target of `kind` (`None`: the evidence).
fn fits(producer: &SchedFunction, kind: Option<&str>) -> bool {
    match (producer.scope, kind) {
        (AnalyzerScope::Evidence, None) => true,
        (AnalyzerScope::Target, Some(kind)) => producer.applies_to(kind),
        (AnalyzerScope::Evidence | AnalyzerScope::Target | AnalyzerScope::Files, _) => false,
    }
}

/// The job key a run of `function` on `target_key` publishes under.
pub fn job_key(function: &str, target_key: &str) -> String {
    format!("{function}#{target_key}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_round_trip_and_ignore_old_values() {
        let waits = vec![
            Wait {
                task_id: 12,
                optional: false,
            },
            Wait {
                task_id: 15,
                optional: true,
            },
        ];
        assert_eq!(format_waits(&waits), "12,15?");
        assert_eq!(parse_waits("12,15?"), waits);
        assert_eq!(parse_waits(""), Vec::new());
        assert_eq!(parse_waits("org.old/function"), Vec::new());
    }
}
