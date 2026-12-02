//! Automatic startup tasks and follow-ups after publishing profile facts.
//!
//! - When evidence opens, create one task per automatic evidence-scoped function without fact
//!   requirements, or one per applicable detected system or detector target for target scope.
//! - On success, the function's provided facts wake automatic functions that require them on the
//!   same evidence and target. Each required fact needs a successful publisher on that target or
//!   the whole evidence. Any prior task for the same job prevents automatic recreation, breaking
//!   cycles and leaving reruns to the user.
//! - On failure or cancellation, do not create follow-ups.
//!
//! Tasks with `trigger = auto` requeue on going offline. Tasks with `trigger = manually` fail
//! instead.

use super::{
    functions::{FunctionRegistry, SchedFunction},
    model::{NewTask, SchedTaskRecord, SchedTaskStatus, TaskParams},
    store::{InsertOutcome, TaskStore},
};
use crate::core::{
    analysis::identify::targets::{kind_of_id, TargetEntry},
    extensions::plugin::{AnalyzerScope, TaskTrigger},
};

/// A target a target-scope task can run on: an identified system or a
/// target a detector found.
#[derive(Clone, Debug, PartialEq)]
pub struct LocatedTarget {
    /// `linux@part:2`, `app.chrome@part:3/Users/alice/…/Default`.
    pub id: String,
    /// `os.linux`, `app.chrome`.
    pub kind: String,
    pub label: String,
    /// The target it was found on (a found target's system).
    pub parent: Option<String>,
}

impl From<TargetEntry> for LocatedTarget {
    fn from(entry: TargetEntry) -> Self {
        Self {
            id: entry.id,
            kind: entry.kind,
            label: entry.label,
            parent: entry.parent,
        }
    }
}

/// Task ownership context, including the ledger evidence key and target arguments.
#[derive(Clone, Debug, PartialEq)]
pub struct TaskTarget {
    pub evidence_id: i64,
    pub params: TaskParams,
}

pub fn new_task_for_function(
    function: &SchedFunction,
    target: &TaskTarget,
    trigger: TaskTrigger,
    parent_tid: Option<i64>,
) -> NewTask {
    NewTask {
        name: function.function.clone(),
        display_name: function.display_name.clone(),
        type_name: function.type_name.clone(),
        evidence_id: target.evidence_id,
        plugin_id: function.plugin_id.clone(),
        analyzer: function.analyzer.clone(),
        trigger,
        parent_tid,
        params: target.params.clone(),
        single_instance: function.single_instance,
        internal: function.internal,
        depends_on: String::new(),
    }
}

/// The params of a target-scope task on `target` (its id is kept in
/// `systemId`, which systems have used from the start).
pub fn target_params(target: &LocatedTarget) -> TaskParams {
    TaskParams {
        system_id: Some(target.id.clone()),
        target_label: Some(target.label.clone()),
        ..TaskParams::default()
    }
}

/// Create initial tasks automatically when evidence opens.
pub fn create_first_tasks(
    store: &TaskStore,
    registry: &FunctionRegistry,
    evidence_id: i64,
    targets: &[LocatedTarget],
) -> anyhow::Result<Vec<InsertOutcome>> {
    let mut outcomes = Vec::new();
    for function in registry.auto_roots() {
        let targets: Vec<TaskParams> = match function.scope {
            AnalyzerScope::Evidence => vec![TaskParams::default()],
            AnalyzerScope::Target => targets
                .iter()
                .filter(|target| function.applies_to(&target.kind))
                .map(target_params)
                .collect(),
            // Files runs start only when the user selects files.
            AnalyzerScope::Files => Vec::new(),
        };
        for params in targets {
            let target = TaskTarget {
                evidence_id,
                params,
            };
            let new_task = new_task_for_function(function, &target, TaskTrigger::Auto, None);
            let outcome = store.insert_task(&new_task)?;
            tracing::info!(
                "evidence {evidence_id} auto task {} on {:?}: {:?}",
                function.function,
                target.params.target_key(),
                outcome.record().status
            );
            outcomes.push(outcome);
        }
    }
    Ok(outcomes)
}

/// After a successful task, create follow-ups for its published facts. See the module
/// documentation.
pub fn check_follow_ups(
    store: &TaskStore,
    registry: &FunctionRegistry,
    finished: &SchedTaskRecord,
) -> anyhow::Result<Vec<InsertOutcome>> {
    if finished.status != SchedTaskStatus::Success {
        return Ok(Vec::new());
    }
    let Some(function) = registry.get(&finished.name) else {
        return Ok(Vec::new());
    };
    let mut outcomes = Vec::new();
    // Automatic readers of what the task emitted, on the same target.
    for reader in registry.readers_of(&function.function) {
        let params = match (reader.scope, &finished.params.system_id) {
            (AnalyzerScope::Target, Some(target_id))
                if kind_of_id(target_id).is_some_and(|kind| reader.applies_to(&kind)) =>
            {
                TaskParams {
                    system_id: Some(target_id.clone()),
                    target_label: finished.params.target_label.clone(),
                    ..TaskParams::default()
                }
            }
            (AnalyzerScope::Evidence, None) => TaskParams::default(),
            (AnalyzerScope::Target | AnalyzerScope::Evidence | AnalyzerScope::Files, _) => continue,
        };
        if store.has_task(&reader.function, finished.evidence_id, params.target_key())? {
            continue;
        }
        let new_task = new_task_for_function(
            reader,
            &TaskTarget {
                evidence_id: finished.evidence_id,
                params,
            },
            TaskTrigger::Auto,
            Some(finished.id),
        );
        outcomes.push(store.insert_task(&new_task)?);
    }
    if function.provides.is_empty() {
        return Ok(outcomes);
    }
    for dependent in registry.waiting_for(&function.provides) {
        let params = match dependent.scope {
            AnalyzerScope::Target => match &finished.params.system_id {
                Some(target_id)
                    if kind_of_id(target_id).is_some_and(|kind| dependent.applies_to(&kind)) =>
                {
                    TaskParams {
                        system_id: Some(target_id.clone()),
                        target_label: finished.params.target_label.clone(),
                        ..TaskParams::default()
                    }
                }
                // The facts belong to no target the dependent applies to.
                Some(_) | None => continue,
            },
            AnalyzerScope::Evidence => TaskParams::default(),
            AnalyzerScope::Files => continue,
        };
        let target_key = params.target_key().to_owned();
        if !requirements_met(
            store,
            registry,
            dependent,
            finished.evidence_id,
            &target_key,
        )? {
            continue;
        }
        if store.has_task(&dependent.function, finished.evidence_id, &target_key)? {
            continue;
        }
        let target = TaskTarget {
            evidence_id: finished.evidence_id,
            params,
        };
        let new_task =
            new_task_for_function(dependent, &target, TaskTrigger::Auto, Some(finished.id));
        let outcome = store.insert_task(&new_task)?;
        if let InsertOutcome::Created(record) = &outcome {
            tracing::info!(
                "task {} published {:?} -> follow-up {} (tid {})",
                finished.name,
                function.provides,
                dependent.function,
                record.id
            );
        }
        outcomes.push(outcome);
    }
    Ok(outcomes)
}

/// Every fact `dependent` requires has a provider that succeeded on the
/// same target or on the whole evidence.
fn requirements_met(
    store: &TaskStore,
    registry: &FunctionRegistry,
    dependent: &SchedFunction,
    evidence_id: i64,
    target_key: &str,
) -> anyhow::Result<bool> {
    for fact in &dependent.requires {
        let mut provided = false;
        for provider in registry.providers_of(fact) {
            let targets = store.succeeded_targets(&provider.function, evidence_id)?;
            if targets
                .iter()
                .any(|target| target == target_key || target.is_empty())
            {
                provided = true;
                break;
            }
        }
        if !provided {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::extensions::task_scheduler::{
        functions::tests::{chain_definitions, definition},
        store::tests::{insert_evidence, temp_store},
    };

    #[test]
    fn evidence_online_creates_auto_roots_per_target() {
        let (_dir, store) = temp_store();
        let evidence_id = insert_evidence(&store, "image-1");
        let mut definitions = chain_definitions();
        definitions.push(definition(serde_json::json!({
            "id": "org.test.system",
            "name": "System",
            "analyzers": [{
                "id": "base",
                "label": "Base",
                "target": "os.linux",
                "trigger": "auto",
            }],
        })));
        definitions.push(definition(serde_json::json!({
            "id": "org.test.app",
            "name": "App",
            "analyzers": [{
                "id": "profile",
                "label": "Profile",
                "target": "app.demo",
                "trigger": "auto",
            }],
        })));
        let registry = FunctionRegistry::from_definitions(&definitions);
        let systems = [
            LocatedTarget {
                id: "linux@part:2".to_owned(),
                kind: "os.linux".to_owned(),
                label: "Kali · part:2".to_owned(),
                parent: None,
            },
            LocatedTarget {
                id: "windows@part:3".to_owned(),
                kind: "os.windows".to_owned(),
                label: "Windows · part:3".to_owned(),
                parent: None,
            },
            LocatedTarget {
                id: "app.demo@part:2/home/kali/.demo/main".to_owned(),
                kind: "app.demo".to_owned(),
                label: "Demo kali/main".to_owned(),
                parent: Some("linux@part:2".to_owned()),
            },
        ];
        let outcomes =
            create_first_tasks(&store, &registry, evidence_id, &systems).expect("first tasks");
        let created: Vec<(String, String)> = outcomes
            .iter()
            .map(|outcome| {
                let record = outcome.record();
                (record.name.clone(), record.params.target_key().to_owned())
            })
            .collect();
        assert_eq!(
            created,
            vec![
                (
                    "org.test.app/profile".to_owned(),
                    "app.demo@part:2/home/kali/.demo/main".to_owned()
                ),
                ("org.test.first/stage_one".to_owned(), String::new()),
                ("org.test.system/base".to_owned(), "linux@part:2".to_owned()),
            ]
        );
        assert!(outcomes
            .iter()
            .all(|outcome| outcome.record().info.trigger == TaskTrigger::Auto));

        // Coming online again hits the single-instance tasks.
        let again =
            create_first_tasks(&store, &registry, evidence_id, &systems).expect("first tasks");
        assert!(again
            .iter()
            .all(|outcome| matches!(outcome, InsertOutcome::Existing(_))));
    }

    #[test]
    fn published_facts_create_follow_ups_once() {
        let (_dir, store) = temp_store();
        let evidence_id = insert_evidence(&store, "image-1");
        let registry = FunctionRegistry::from_definitions(&chain_definitions());
        let mut first = create_first_tasks(&store, &registry, evidence_id, &[])
            .expect("first")
            .remove(0)
            .into_record();
        first = store
            .update_status(first.id, SchedTaskStatus::Failed, Some("x"))
            .expect("fail")
            .expect("row");
        assert!(check_follow_ups(&store, &registry, &first)
            .expect("follow-ups")
            .is_empty());

        first = store
            .update_status(first.id, SchedTaskStatus::Success, None)
            .expect("success")
            .expect("row");
        let next = check_follow_ups(&store, &registry, &first).expect("follow-ups");
        assert_eq!(next.len(), 1);
        let InsertOutcome::Created(second) = &next[0] else {
            panic!("the follow-up must be created");
        };
        assert_eq!(second.name, "org.test.second/stage_two");
        assert_eq!(second.info.parent_tid, Some(first.id));
        assert_eq!(second.info.trigger, TaskTrigger::Auto);
        assert!(second.internal);
        assert_eq!(second.evidence_id, evidence_id);

        // The follow-up is not created twice, even once it has finished.
        store
            .update_status(second.id, SchedTaskStatus::Success, None)
            .expect("second done");
        assert!(check_follow_ups(&store, &registry, &first)
            .expect("again")
            .is_empty());
    }
}
