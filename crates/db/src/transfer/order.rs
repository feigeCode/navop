use std::collections::{HashMap, HashSet};

use super::{TransferError, TransferStage, TransferTablePlan};

pub(super) fn order_transfer_plans(
    plans: Vec<TransferTablePlan>,
) -> Result<Vec<TransferTablePlan>, TransferError> {
    let indexes = plan_indexes(&plans);
    let dependencies = plan_dependencies(&plans, &indexes);
    let mut remaining = (0..plans.len()).collect::<HashSet<_>>();
    let mut ordered = Vec::with_capacity(plans.len());
    while !remaining.is_empty() {
        let next = (0..plans.len()).find(|index| {
            remaining.contains(index)
                && dependencies[*index]
                    .iter()
                    .all(|dependency| !remaining.contains(dependency))
        });
        let Some(index) = next else {
            return Err(TransferError::new(
                TransferStage::Preflight,
                "circular foreign-key dependencies require an explicit migration plan",
            ));
        };
        remaining.remove(&index);
        ordered.push(plans[index].clone());
    }
    Ok(ordered)
}

fn plan_indexes(plans: &[TransferTablePlan]) -> HashMap<String, usize> {
    plans
        .iter()
        .enumerate()
        .map(|(index, plan)| (plan.source_table.to_lowercase(), index))
        .collect()
}

fn plan_dependencies(
    plans: &[TransferTablePlan],
    indexes: &HashMap<String, usize>,
) -> Vec<HashSet<usize>> {
    plans
        .iter()
        .enumerate()
        .map(|(index, plan)| {
            plan.dependencies
                .iter()
                .filter_map(|name| indexes.get(&name.to_lowercase()).copied())
                .filter(|dependency| *dependency != index)
                .collect()
        })
        .collect()
}

#[cfg(test)]
#[path = "order_tests.rs"]
mod tests;
