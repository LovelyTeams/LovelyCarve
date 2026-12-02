//! Compute analyzer `reads` dependencies once when constructing the registry.
//!
//! - A producer emits the requested record type or a type with the requested feature, has a
//!   non-file target, and supplies every read field with the expected type. Record the producer
//!   plugin, version, and field when excluding an incompatible match.
//! - Mark an analyzer unavailable if a required read has no producer. Include the missing
//!   dependency in the reason.
//! - Mark cycles unavailable and list the cycle in the reason.
//! - A consumer is also unavailable if every producer of a required read is unavailable.

use std::collections::{BTreeSet, HashMap};

use lovelycarve_plugin::{
    descriptor::kind_reads,
    schema::{traits, RecordSchema},
};

use super::functions::SchedFunction;
use crate::core::extensions::plugin::AnalyzerScope;

/// Fills each function's read producers and `unavailable` (see the module
/// docs). `schemas` holds the record schemas of each function's package, by
/// function name.
pub(super) fn resolve(
    functions: &mut [SchedFunction],
    schemas: &HashMap<String, Vec<RecordSchema>>,
) {
    let snapshot: Vec<SchedFunction> = functions.to_vec();
    for function in functions.iter_mut() {
        for read in &mut function.reads {
            let mut mismatch = None;
            for producer in &snapshot {
                if producer.function == function.function || producer.scope == AnalyzerScope::Files
                {
                    continue;
                }
                let package = schemas
                    .get(&producer.function)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                match producer_fits(read, producer, package) {
                    Fit::Fits => read.producers.push(producer.function.clone()),
                    Fit::Mismatch(reason) => mismatch = mismatch.or(Some(reason)),
                    Fit::Unrelated => {}
                }
            }
            if read.producers.is_empty() && !read.optional && function.unavailable.is_none() {
                function.unavailable = Some(mismatch.unwrap_or_else(|| missing(read)));
            }
        }
    }
    mark_cycles(functions);
    propagate(functions);
}

enum Fit {
    Fits,
    Mismatch(String),
    Unrelated,
}

/// Whether `producer` produces what `read` reads with fitting fields.
fn producer_fits(
    read: &super::functions::FunctionRead,
    producer: &SchedFunction,
    package: &[RecordSchema],
) -> Fit {
    let emitted = package
        .iter()
        .filter(|schema| producer.emits.contains(&schema.record_type));
    let mut related = false;
    for schema in emitted {
        let roles = match read.source.strip_prefix('@') {
            Some(name) => match traits::roles(schema, name) {
                Some(roles) => roles,
                None => continue,
            },
            None if schema.record_type == read.source => read
                .fields
                .iter()
                .map(|field| (field.id.clone(), field.id.clone()))
                .collect(),
            None => continue,
        };
        related = true;
        for field in &read.fields {
            let stored = roles
                .get(&field.id)
                .and_then(|id| schema.fields.iter().find(|candidate| &candidate.id == id));
            match stored {
                Some(stored) if kind_reads(field.kind, stored.kind) => {}
                Some(stored) => {
                    return Fit::Mismatch(format!(
                        "{} {} 的 {}.{} 是 {}，读取要求 {}",
                        producer.plugin_id,
                        producer.plugin_version,
                        schema.record_type,
                        stored.id,
                        stored.kind.as_str(),
                        field.kind.as_str()
                    ));
                }
                // A trait role the type does not map reads as empty.
                None if read.source.starts_with('@') => {}
                None => {
                    return Fit::Mismatch(format!(
                        "{} {} 的 {} 没有字段 {}",
                        producer.plugin_id, producer.plugin_version, schema.record_type, field.id
                    ));
                }
            }
        }
    }
    if related {
        Fit::Fits
    } else {
        Fit::Unrelated
    }
}

fn missing(read: &super::functions::FunctionRead) -> String {
    match &read.provided_by {
        Some(provider) => format!(
            "缺少产出 {} 的插件 {}（{}）",
            read.source, provider.id, provider.version
        ),
        None => format!("没有已安装的分析器产出 {}", read.source),
    }
}

/// Marks the functions on a cycle of read relations (Tarjan's strongly
/// connected components; a component of one is a cycle only with a self
/// edge, which the SDK already refuses).
fn mark_cycles(functions: &mut [SchedFunction]) {
    let index_of: HashMap<&str, usize> = functions
        .iter()
        .enumerate()
        .map(|(index, function)| (function.function.as_str(), index))
        .collect();
    let edges: Vec<Vec<usize>> = functions
        .iter()
        .map(|function| {
            function
                .reads
                .iter()
                .flat_map(|read| &read.producers)
                .filter_map(|producer| index_of.get(producer.as_str()).copied())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        })
        .collect();
    for component in strongly_connected(&edges) {
        if component.len() < 2 {
            continue;
        }
        let mut names: Vec<&str> = component
            .iter()
            .map(|index| functions[*index].function.as_str())
            .collect();
        names.sort_unstable();
        let first = names[0];
        let reason = format!("读取关系成环：{} → {first}", names.join(" → "));
        for index in component {
            functions[index].unavailable = Some(reason.clone());
        }
    }
}

/// Tarjan's algorithm, iteratively.
fn strongly_connected(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let count = edges.len();
    let mut index = vec![usize::MAX; count];
    let mut low = vec![0; count];
    let mut on_stack = vec![false; count];
    let mut stack = Vec::new();
    let mut next = 0;
    let mut components = Vec::new();
    for root in 0..count {
        if index[root] != usize::MAX {
            continue;
        }
        let mut work = vec![(root, 0_usize)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some((node, edge)) = work.pop() {
            if let Some(&target) = edges[node].get(edge) {
                work.push((node, edge + 1));
                if index[target] == usize::MAX {
                    index[target] = next;
                    low[target] = next;
                    next += 1;
                    stack.push(target);
                    on_stack[target] = true;
                    work.push((target, 0));
                } else if on_stack[target] {
                    low[node] = low[node].min(index[target]);
                }
                continue;
            }
            if let Some(&(parent, _)) = work.last() {
                low[parent] = low[parent].min(low[node]);
            }
            if low[node] == index[node] {
                let mut component = Vec::new();
                while let Some(member) = stack.pop() {
                    on_stack[member] = false;
                    component.push(member);
                    if member == node {
                        break;
                    }
                }
                components.push(component);
            }
        }
    }
    components
}

/// A function whose required read has no available producer left is
/// unavailable too, until nothing changes.
fn propagate(functions: &mut [SchedFunction]) {
    loop {
        let unavailable: HashMap<String, bool> = functions
            .iter()
            .map(|function| (function.function.clone(), function.unavailable.is_some()))
            .collect();
        let mut changed = false;
        for function in functions.iter_mut() {
            if function.unavailable.is_some() {
                continue;
            }
            let blocked = function.reads.iter().find(|read| {
                !read.optional
                    && !read.producers.is_empty()
                    && read
                        .producers
                        .iter()
                        .all(|producer| unavailable.get(producer).copied().unwrap_or(true))
            });
            if let Some(read) = blocked {
                function.unavailable = Some(format!("产出 {} 的分析器都不可用", read.source));
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::functions::{tests::definition, FunctionRegistry};

    /// A package whose analyzer `analyzer` reads `source` (field `name` as
    /// `kind`).
    fn reader(
        id: &str,
        analyzer: &str,
        source: &str,
        kind: &str,
        optional: bool,
    ) -> serde_json::Value {
        json!({
            "id": id,
            "analyzers": [{
                "id": analyzer,
                "target": "os.linux",
                "reads": [{
                    "type": source,
                    "fields": [{ "id": "name", "kind": kind }],
                    "optional": optional,
                }],
            }],
        })
    }

    #[test]
    fn reads_find_their_producers_and_refuse_cycles() {
        let registry = FunctionRegistry::from_definitions(&[
            definition(json!({
                "id": "org.test.keys",
                "analyzers": [{ "id": "keys", "target": "os.linux" }],
            })),
            definition(reader(
                "org.test.chat",
                "messages",
                "test.keys",
                "text",
                false,
            )),
            definition(reader("org.test.wrong", "wrong", "test.keys", "int", false)),
            definition(reader("org.test.a", "a", "test.b", "text", false)),
            definition(reader("org.test.b", "b", "test.a", "text", false)),
            definition(reader("org.test.after", "after", "test.a", "text", false)),
            definition(reader(
                "org.test.lonely",
                "lonely",
                "test.missing",
                "text",
                false,
            )),
            definition(reader(
                "org.test.relaxed",
                "relaxed",
                "test.missing",
                "text",
                true,
            )),
        ]);
        let unavailable = |name: &str| {
            registry
                .get(name)
                .and_then(|function| function.unavailable.clone())
        };
        assert_eq!(unavailable("org.test.chat/messages"), None);
        assert_eq!(
            registry
                .get("org.test.chat/messages")
                .map(|function| function.reads[0].producers.clone()),
            Some(vec!["org.test.keys/keys".to_owned()])
        );
        assert_eq!(
            unavailable("org.test.wrong/wrong").as_deref(),
            Some("org.test.keys 1.0.0 的 test.keys.name 是 text，读取要求 int")
        );
        let cycle = "读取关系成环：org.test.a/a → org.test.b/b → org.test.a/a";
        assert_eq!(unavailable("org.test.a/a").as_deref(), Some(cycle));
        assert_eq!(unavailable("org.test.b/b").as_deref(), Some(cycle));
        assert_eq!(
            unavailable("org.test.after/after").as_deref(),
            Some("产出 test.a 的分析器都不可用")
        );
        assert_eq!(
            unavailable("org.test.lonely/lonely").as_deref(),
            Some("没有已安装的分析器产出 test.missing")
        );
        assert_eq!(unavailable("org.test.relaxed/relaxed"), None);
    }
}
